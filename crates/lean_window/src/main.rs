//! `leanium-window`: opens the browser window, or runs a script in it.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::ffi::OsString;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::rc::Rc;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_net::{ClearWhat, Client, ClientConfig, Profile, ProfileMode};
use lean_window::input::{Key, Mods};
use lean_shell::session::Cursor;
use lean_window::script::{self, Runner, Step};
use lean_window::scroll::Phase;
use lean_window::recover::{Saved, ARGUMENT};
use lean_window::updates::{self, Stay, Trial};
use lean_window::{offscreen, Browser, House, Options, Placement, Recovery, Thrown, Wish};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalSize};
use winit::event::{DeviceEvent, DeviceId, ElementState, Ime, MouseButton, MouseScrollDelta, StartCause, TouchPhase, WindowEvent};
use winit::event_loop::{
    ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy, OwnedDisplayHandle,
};
use winit::keyboard::{Key as WinitKey, KeyCode, NamedKey, PhysicalKey};
use winit::window::{CursorGrabMode, CursorIcon, Fullscreen, Theme, Window, WindowId};

#[cfg(target_os = "macos")]
mod mac;
mod drops;

const USAGE: &str = "\
usage: leanium-window [OPTIONS] [URL]

  --size WxH          window size in CSS px (default: as the last time, or
                      1280x800)
  --scale N           device pixels per CSS px instead of the display's factor
  --search-url URL    search engine; %s stands for the search term, instead of
                      the one in the settings
  --http-cache-mb N   size of the HTTP cache (default 8, 0 turns it off)
  --no-images         do not load images
  --local-only        contact this machine only; no other host is found (for
                      benchmarks on saved pages)
  --page-processes    experiment, off by default: show each page in a fenced
                      process of its own (leanium-page)
  --one-process       show all pages in the process of the window, as is the
                      default; either goes before the settings
  --webgl             allow WebGL (default on Apple silicon), overriding settings
  --no-webgl          disable WebGL for this run, overriding settings
  --console           print what pages write to the console
  --freeze-after S    freeze pages in background tabs after S seconds (default 30)
  --discard-after S   drop pages of tabs not used for S seconds and load them
                      again when they are shown (default 3600)
  --memory-budget MB  freeze and drop background tabs to stay below that
  --raster-threads N  paint tiles on up to N threads (default 1)
  --profile DIR       keep cookies and the HTTP cache there instead of in the
                      user's data directory
  --downloads DIR     save files there instead of in the user's folder for
                      downloads; with --script nothing is saved without it
  --incognito         only private windows, which keep nothing; with --script
                      nothing is kept anyway
  --clear-data        delete cookies, caches and all else that sites have left in
                      the profile, then quit; saved passwords stay
  --clear-passwords   delete the saved passwords, then quit; with --clear-data both
  --script FILE       run a script (see lean_window::script), then quit
                      use 'scheme dark' or 'scheme light' (default light)
  --stand-ins         with --script and --profile, for tests: passwords can be
                      saved and pages can ask for permissions, but with a key
                      that is no secret, a clipboard inside the process, and
                      somebody who always says that he is the user. DIR has to be
                      new or made this way; implies --local-only
  --compositor NAME   who puts tiles together: cpu, or gpu if it was built in
  --offscreen         with --script: do not open a window
  --recover PROGRAM   with --script: after a crash, PROGRAM is started with the
                      tabs. Without --script the window itself is; private ones
                      too, as the tabs are only kept in memory

Cmd+N opens another window, Cmd+Shift+N a private one: that knows nothing of
the others and keeps nothing.
In the address bar: Cmd+D (Ctrl+D) keeps a bookmark or offers to edit it,
about:history lists the pages that were seen, about:bookmarks lists them, about:bookmarks?import=FILE reads an exported
bookmarks file, about:settings shows the settings,
about:passwords the saved passwords. Cmd++, Cmd+- and Cmd+0
(Ctrl) make the pages of a site larger, smaller, or as they were.

Exit codes: 0 success, 1 the script failed, 2 wrong usage, 3 no window possible.";

/// The program that starts the window again after a crash, next to this one.
const WATCHER: &str = if cfg!(windows) { "leanium-watch.exe" } else { "leanium-watch" };

struct Args {
    options: Options,
    size: (u32, u32),
    /// It was asked for, so the last place of the window does not count.
    size_given: bool,
    scale: Option<f32>,
    url: Option<String>,
    script: Option<Vec<(usize, script::Command)>>,
    offscreen: bool,
    profile: Option<PathBuf>,
    incognito: bool,
    stand_ins: bool,
    clear_data: bool,
    clear_passwords: bool,
    gpu: bool,
    /// Started after a crash with the list of tabs on its standard input.
    recovered: bool,
    /// All arguments but the address, which is one of the tabs then.
    again: Vec<OsString>,
}

fn seconds(text: &str) -> Result<Duration, String> {
    let time = text.parse().ok().and_then(|s| Duration::try_from_secs_f64(s).ok());
    time.filter(|d| d.as_secs() < 1 << 30).ok_or(format!("not a time: {text}"))
}

// Scripted windows have the same language preferences. Only interactive
// services (pickers, prompts, etc.) depend on the presence of a script.
fn window_options() -> Options {
    Options { languages: lean_sys::languages(), page_processes: lean_window::PAGE_PROCESSES, ..Options::default() }
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        options: window_options(),
        size: (1280, 800),
        size_given: false,
        scale: None,
        url: None,
        script: None,
        offscreen: false,
        profile: None,
        incognito: false,
        stand_ins: false,
        clear_data: false,
        clear_passwords: false,
        gpu: false,
        recovered: false,
        again: Vec::new(),
    };
    let mut recover = None;
    let all: Vec<String> = std::env::args().skip(1).collect();
    let mut args = all.iter().cloned();
    while let Some(arg) = args.next() {
        let at = all.len() - args.len() - 1;
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--size" => {
                let v = value()?;
                let size = v
                    .split_once('x')
                    .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
                a.size = size
                    .filter(|s: &(u32, u32)| {
                        (1..=16_384).contains(&s.0) && (1..=16_384).contains(&s.1)
                    })
                    .ok_or(format!("not a size: {v}"))?;
                a.size_given = true;
            }
            "--scale" => {
                let v = value()?;
                a.scale = Some(
                    v.parse()
                        .ok()
                        .filter(|s| (0.25..=8.0).contains(s))
                        .ok_or(format!("not a scale: {v}"))?,
                );
            }
            "--search-url" => {
                a.options.search_url = value()?;
                a.options.search_given = true;
                if !a.options.search_url.contains("%s") {
                    return Err("--search-url needs %s in it".into());
                }
            }
            "--http-cache-mb" => {
                let v = value()?;
                let mb: usize = v
                    .parse()
                    .ok()
                    .filter(|n| *n <= 4096)
                    .ok_or(format!("not a size: {v}"))?;
                a.options.http_cache_bytes = mb << 20;
            }
            "--freeze-after" => a.options.freeze_after = seconds(&value()?)?,
            "--discard-after" => a.options.discard_after = seconds(&value()?)?,
            "--memory-budget" => {
                let v = value()?;
                let mb = v.parse::<u64>().ok().filter(|n| (1..1 << 30).contains(n));
                a.options.memory_budget = Some(mb.ok_or(format!("not a size: {v}"))? << 20);
            }
            "--raster-threads" => {
                let v = value()?;
                a.options.raster_threads =
                    v.parse().ok().filter(|n| (1..=16).contains(n)).ok_or(format!("not a number of threads: {v}"))?;
            }
            "--console" => a.options.console = true,
            "--webgl" | "--no-webgl" => {
                a.options.webgl = arg == "--webgl";
                a.options.webgl_given = true;
            }
            "--no-images" => a.options.load_images = false,
            "--script" => {
                let file = value()?;
                let text = std::fs::read_to_string(&file)
                    .map_err(|e| format!("cannot read {file}: {e}"))?;
                a.script = Some(script::parse(&text).map_err(|e| format!("{file}: {e}"))?);
            }
            "--local-only" => a.options.local_only = true,
            "--page-processes" | "--one-process" => {
                a.options.page_processes = arg == "--page-processes";
                a.options.page_processes_given = true;
            }
            "--offscreen" => a.offscreen = true,
            "--profile" => a.profile = Some(value()?.into()),
            "--downloads" => a.options.downloads = Some(value()?.into()),
            "--incognito" => a.incognito = true,
            "--stand-ins" => a.stand_ins = true,
            "--compositor" => {
                a.gpu = match value()?.as_str() {
                    "cpu" => false,
                    "gpu" if cfg!(feature = "gpu") => true,
                    "gpu" => return Err("this build has no GPU compositor (cargo feature `gpu`)".into()),
                    v => return Err(format!("not a compositor: {v}")),
                };
            }
            "--clear-data" => a.clear_data = true,
            "--clear-passwords" => a.clear_passwords = true,
            "--recover" => recover = Some(value()?.into()),
            ARGUMENT => {
                a.recovered = true;
                continue;
            }
            // Said by `updates::begin`, which looks for it itself.
            updates::EXCHANGED => continue,
            "--help" | "-h" => return Err(String::new()),
            _ if arg.starts_with('-') => return Err(format!("unknown option {arg}")),
            _ => {
                a.url = Some(arg);
                continue;
            }
        }
        a.again.extend(all[at..all.len() - args.len()].iter().map(OsString::from));
    }
    let own = std::env::current_exe().ok();
    let window = recover.or_else(|| own.clone().filter(|_| a.script.is_none()));
    if let (Some(window), Some(watcher)) = (window, own.map(|p| p.with_file_name(WATCHER))) {
        a.options.recovery = Some(Recovery { watcher, window, args: a.again.clone() });
    }
    if a.options.search_url == lean_window::NO_SEARCH && a.script.is_none() {
        a.options.search_url = "https://html.duckduckgo.com/html/?q=%s".into();
    }
    if a.options.downloads.is_none() && a.script.is_none() {
        a.options.downloads = lean_window::downloads::default_dir();
    }
    if a.script.is_none() {
        a.options.chooser = lean_window::Chooser::of_system();
        a.options.saver = lean_window::Saver::of_system();
        a.options.folders = lean_window::FolderChooser::of_system();
        a.options.notifier = lean_window::Notifier::of_system();
        a.options.keeper = lean_window::Keeper::of_system();
        a.options.stage = lean_window::Stage::of_system();
        a.options.locator = lean_window::Locator::of_system();
        a.options.opener = Some(lean_window::Opener::of_system());
        a.options.file_opener = Some(lean_window::downloads::FileOpener::of_system());
        a.options.network = Some(lean_window::Network::of_system());
        a.options.pasteboard = Some(lean_window::Pasteboard::of_system());
        a.options.authenticator = lean_window::Authenticator::of_system();
    }
    a.options.windows = a.script.is_none();
    a.options.prints = cfg!(target_os = "macos") && a.script.is_none();
    a.options.shares = a.options.prints;
    a.options.private = a.incognito;
    if a.script.is_some() {
        // Whoever works at this computer has something else on it.
        lean_window::keep_inside();
    }
    if a.stand_ins {
        if a.script.is_none() || a.profile.is_none() {
            return Err("--stand-ins needs --script and --profile".into());
        }
        lean_window::stand_ins::equip(&mut a.options);
    }
    if a.offscreen && a.script.is_none() {
        return Err("--offscreen needs --script".into());
    }
    if a.offscreen && a.gpu {
        return Err("the GPU compositor needs a window".into());
    }
    if a.incognito && a.profile.is_some() {
        return Err("--incognito keeps nothing, so it takes no --profile".into());
    }
    if (a.clear_data || a.clear_passwords) && (a.incognito || a.script.is_some() || a.url.is_some()) {
        return Err("--clear-data and --clear-passwords only take --profile".into());
    }
    Ok(a)
}

/// The place for the data of applications on this system.
fn default_profile() -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let data = if cfg!(target_os = "macos") {
        var("HOME")?.join("Library/Application Support/Leanium")
    } else if cfg!(windows) {
        var("LOCALAPPDATA")?.join("Leanium")
    } else {
        var("XDG_DATA_HOME").or_else(|| Some(var("HOME")?.join(".local/share")))?.join("leanium")
    };
    Some(data.join("Default"))
}

fn open_profile(a: &Args) -> Result<Option<Profile>, String> {
    // A script is a test or a measurement: the same each time, and it leaves
    // the user's data alone.
    let dir = match &a.profile {
        Some(dir) => Some(dir.clone()),
        None if a.incognito || a.script.is_some() => return Ok(None),
        None => default_profile(),
    };
    if let Some(dir) = dir.as_ref().filter(|_| a.stand_ins) {
        return lean_window::stand_ins::open(dir, default_profile().as_deref()).map(Some);
    }
    let opened = dir.map(|dir| {
        #[cfg(target_os = "macos")]
        if a.profile.is_none() {
            return lean_window::sealed::open(&dir, &lean_window::sealed::Keychain::default());
        }
        lean_shell::open_profile(&dir, None).map_err(|e| format!("cannot open the profile {}: {e}", dir.display()))
    });
    match opened {
        Some(Ok(profile)) => {
            if profile.mode() == ProfileMode::ReadOnly {
                eprintln!("leanium-window: another window uses the profile, so this one keeps nothing");
            }
            Ok(Some(profile))
        }
        Some(Err(e)) if a.profile.is_some() => Err(e),
        // Browsing without is better than not at all.
        failed => {
            let why = failed.and_then(Result::err).unwrap_or("there is no data directory".into());
            eprintln!("leanium-window: {why}; nothing is kept");
            Ok(None)
        }
    }
}

/// Sent to the event loop by page threads.
struct Wake;

/// How pixels get into the window.
enum Surface {
    /// They stay where they are, and the system reads them there.
    #[cfg(target_os = "macos")]
    Shared(lean_sys::WindowSurface),
    /// Each frame is a new image.
    Copied(softbuffer::Surface<OwnedDisplayHandle, Arc<Window>>),
}

impl Surface {
    fn new(window: &Arc<Window>, el: &ActiveEventLoop) -> Result<Surface, String> {
        #[cfg(target_os = "macos")]
        match lean_sys::WindowSurface::new(window) {
            Ok(s) => return Ok(Surface::Shared(s)),
            Err(e) => eprintln!("leanium-window: frames are copied: {e}"),
        }
        let context = softbuffer::Context::new(el.owned_display_handle()).map_err(|e| e.to_string())?;
        softbuffer::Surface::new(&context, window.clone()).map(Surface::Copied).map_err(|e| e.to_string())
    }

    /// Returns whether there was something new to show. If not, no surface is
    /// touched, so that those that are not needed can go.
    fn draw(&mut self, browser: &mut Browser, window: &Window, (w, h): (NonZeroU32, NonZeroU32), now: Instant) -> Result<bool, String> {
        match self {
            #[cfg(target_os = "macos")]
            Surface::Shared(s) => {
                s.resize(w.get(), h.get());
                let is_new = browser.draw_if_new(now, || s.frame())?;
                if is_new {
                    window.pre_present_notify();
                    s.present();
                }
                Ok(is_new)
            }
            Surface::Copied(s) => {
                s.resize(w, h).map_err(|e| e.to_string())?;
                let mut buffer = s.buffer_mut().map_err(|e| e.to_string())?;
                browser.draw(&mut buffer, now);
                window.pre_present_notify();
                buffer.present().map_err(|e| e.to_string())?;
                Ok(true)
            }
        }
    }

    /// Shows everything so many points further down. Returns whether it can.
    #[cfg(target_os = "macos")]
    fn move_down(&mut self, points: f64) -> bool {
        match self {
            Surface::Shared(s) => {
                s.move_down(points);
                true
            }
            Surface::Copied(_) => false,
        }
    }

    /// Nothing has been drawn for a while, or the window cannot be seen.
    fn rest(&mut self) {
        #[cfg(target_os = "macos")]
        if let Surface::Shared(s) = self {
            s.rest();
        }
    }
}

/// Without a frame for this long, only the surface on screen is kept.
const CALM: Duration = Duration::from_millis(500);

/// Another window is so many points right of and below the one in front.
const STEP: f64 = 24.0;

/// A new version that has shown something and goes on for this long is a good one.
const PROBATION: Duration = Duration::from_secs(10);

fn presented(drawn: &mut Option<Instant>) {
    drawn.get_or_insert_with(Instant::now);
}

fn profile_ready(incognito: bool, mode: Option<ProfileMode>) -> bool {
    incognito || mode == Some(ProfileMode::ReadWrite)
}

fn probation_over(drawn: Option<Instant>, now: Instant) -> bool {
    drawn.is_some_and(|first| now.saturating_duration_since(first) >= PROBATION)
}

/// The settings of the system are looked at this often at most.
const ASKING: Duration = Duration::from_secs(1);

/// The system may take this long to give a window the screen.
const PATIENCE: Duration = Duration::from_secs(5);

/// What the window does about a page that fills the screen.
#[derive(Clone, Copy)]
enum Full {
    No,
    /// The window was there already.
    Was,
    /// It is on its way there, since then.
    Goes(Instant),
    There,
}

struct Open {
    /// Answers those who read the window for someone. It goes before the window.
    #[cfg(target_os = "macos")]
    reader: Option<mac::Reader>,
    /// The buttons of the system in the row of the tabs. They go before the window as well.
    #[cfg(target_os = "macos")]
    buttons: Option<lean_sys::TitleButtons>,
    window: Arc<Window>,
    /// Without the GPU.
    surface: Option<Surface>,
    /// When the surface may rest.
    calm_at: Option<Instant>,
    #[cfg(feature = "gpu")]
    gpu: Option<lean_window::gpu::Gpu>,
    browser: Browser,
    title: String,
    /// A page fills the screen.
    full: Full,
    /// Tells of Escape as long as it does.
    #[cfg(target_os = "macos")]
    watch: Option<lean_sys::EscapeWatch>,
    /// Everything is shown so many points further down, below the bars of the system.
    down: f64,
    cursor: CursorIcon,
    /// A page holds the pointer: it is out of sight, and does not move.
    holds: bool,
    /// Files of other programs over the window.
    drops: drops::Drops,
    /// The caret, while there is one and input methods may compose text.
    caret: Option<lean_paint::Rect>,
    /// Time between two refreshes of its display.
    period: Duration,
    /// The next frame may be drawn from this time on.
    frame_due: Instant,
}

struct App {
    args: Args,
    proxy: EventLoopProxy<Wake>,
    /// What the keys that are down were when they were pressed.
    held: HashMap<PhysicalKey, Key>,
    /// Escape went down in fullscreen.
    escape: Arc<AtomicBool>,
    /// The one in front is last.
    windows: Vec<Open>,
    /// What they have together.
    house: Option<Rc<House>>,
    /// All of them are to be closed, one after the other as their pages agree.
    quitting: bool,
    /// That is for a new version, and a window is to be there again.
    restarts: bool,
    /// This is a new version that has yet to run well.
    trial: Option<Trial>,
    /// When the first frame was drawn.
    drawn: Option<Instant>,
    /// The one whose pages are asked about that.
    asks: Option<WindowId>,
    runner: Option<Runner>,
    mods: Mods,
    /// When the system was asked whether the user wants less motion.
    asked: Option<Instant>,
    /// Where the ordinary window in front was seen last.
    place: Option<Placement>,
    exit: u8,
}

/// Device pixels per CSS px: the option, or else the display's factor.
fn phase_of(phase: TouchPhase) -> Phase {
    match phase {
        TouchPhase::Started => Phase::Began,
        TouchPhase::Moved => Phase::Moved,
        TouchPhase::Ended | TouchPhase::Cancelled => Phase::Ended,
    }
}

fn scale_of(window: &Window, forced: Option<f32>) -> f32 {
    forced.unwrap_or(window.scale_factor() as f32)
}

/// Time between two refreshes of the display that the window is on.
fn period_of(window: &Window) -> Option<Duration> {
    let mhz = window.current_monitor()?.refresh_rate_millihertz()?;
    Some(Duration::from_secs_f64(1000.0 / f64::from(mhz.clamp(20_000, 500_000))))
}

/// The screens there are, in points.
fn screens(el: &ActiveEventLoop) -> Vec<[f64; 4]> {
    let screen = |m: winit::monitor::MonitorHandle| {
        let (at, size) = (m.position().to_logical::<f64>(m.scale_factor()), m.size().to_logical::<f64>(m.scale_factor()));
        [at.x, at.y, size.width, size.height]
    };
    el.available_monitors().map(screen).collect()
}

/// Where a window is, unless it fills the screen or cannot be seen.
fn place_of(window: &Window) -> Option<Placement> {
    let hidden = window.is_minimized() == Some(true) || window.is_visible() == Some(false);
    if hidden || window.fullscreen().is_some() {
        return None;
    }
    let scale = window.scale_factor();
    let at = window.outer_position().ok()?.to_logical::<f64>(scale);
    let size = window.inner_size().to_logical::<f64>(scale);
    Some(Placement { x: at.x, y: at.y, width: size.width, height: size.height })
}

impl App {
    /// Notes where the window is, for the next time.
    fn keep_place(&mut self) {
        if self.runner.is_some() {
            return;
        }
        let mut place = None;
        for o in &mut self.windows {
            if let Some(p) = place_of(&o.window) {
                o.browser.set_place(p);
                // Of a private one nothing is written down, not even this.
                if !o.browser.is_private() {
                    place = Some(p);
                }
            }
        }
        if place.is_some() && place != self.place {
            if let (Some(place), Some(profile)) = (place, &self.args.options.profile) {
                place.keep(profile);
            }
            self.place = place;
        }
    }

    /// Where another window goes: a bit below the one in front, if there is room.
    fn beside_front(&self, el: &ActiveEventLoop) -> Option<Placement> {
        let front = self.windows.iter().rev().find_map(|o| place_of(&o.window))?;
        let place = Placement { x: front.x + STEP, y: front.y + STEP, ..front };
        Some(if place.is_on(&screens(el)) { place } else { front })
    }

    /// Opens a window: the first one, or one more that somebody wishes for.
    /// What it was to show stays in `wish` if there is no window for it.
    fn create(&mut self, el: &ActiveEventLoop, wish: &mut Option<Wish>) -> Result<(), String> {
        let (w, h) = self.args.size;
        #[cfg(target_os = "macos")]
        let private = self.args.incognito || wish.as_ref().is_some_and(Wish::is_private);
        let scripted = self.runner.is_some();
        let mut attributes = Window::default_attributes()
            .with_title("Leanium")
            // What reads the window has to be there before it is seen. Showing it later gives
            // it the keyboard, so that of a script is there at once.
            .with_visible(scripted || !cfg!(target_os = "macos"))
            // A scripted run should not take the keyboard from whoever is working.
            .with_active(!scripted);
        // As it was the last time, if there still is a screen there.
        let asked = scripted || self.args.size_given || self.args.scale.is_some();
        let known = |p: &Placement| p.is_good() && p.is_on(&screens(el));
        let last = match &*wish {
            Some(wish) => wish.place().filter(known).or_else(|| self.beside_front(el)),
            None => self.args.options.profile.as_ref().filter(|_| !asked).and_then(Placement::read).filter(known),
        };
        attributes = match self.args.scale {
            _ if last.is_some() => {
                let size = last.map_or((1280.0, 800.0), |p| (p.width, p.height));
                attributes.with_inner_size(LogicalSize::new(size.0, size.1))
            }
            Some(s) => attributes.with_inner_size(PhysicalSize::new(w as f32 * s, h as f32 * s)),
            None => attributes.with_inner_size(LogicalSize::new(w, h)),
        };
        #[cfg(target_os = "macos")]
        if !scripted {
            use winit::platform::macos::WindowAttributesExtMacOS;
            // The tabs are its bar. The title stays the name of the window for all others. A
            // script counts from the top of the page area and keeps the bar of the system.
            attributes = attributes.with_titlebar_transparent(true).with_title_hidden(true).with_fullsize_content_view(true);
        }
        let window = Arc::new(el.create_window(attributes).map_err(|e| e.to_string())?);
        if let Some(p) = last {
            window.set_outer_position(LogicalPosition::new(p.x, p.y));
        }
        #[cfg(target_os = "macos")]
        if private && !lean_sys::keep_no_state(&*window) {
            return Err("the system would keep what is in a private window".into());
        }
        #[cfg(target_os = "macos")]
        let reader = if scripted { None } else { mac::Reader::new(&window, self.proxy.clone()) };
        #[cfg(target_os = "macos")]
        let buttons = if scripted {
            None
        } else {
            let row = f64::from(lean_window::ui::TABS) * f64::from(scale_of(&window, self.args.scale)) / window.scale_factor();
            let buttons = lean_sys::TitleButtons::new(&*window, row);
            if buttons.is_none() {
                eprintln!("leanium-window: the buttons of the window are not in the row of the tabs");
            }
            buttons
        };
        #[cfg(target_os = "macos")]
        if !scripted {
            window.set_visible(true);
        }
        let mut surface = None;
        if !self.args.gpu {
            surface = Some(Surface::new(&window, el)?);
        }
        #[cfg(feature = "gpu")]
        let gpu = match self.args.gpu {
            true => Some(lean_window::gpu::Gpu::new(window.clone())?),
            false => None,
        };
        let size = window.inner_size();
        let proxy = self.proxy.clone();
        let waker = Arc::new(move || {
            // Fails only when the event loop has ended.
            let _ = proxy.send_event(Wake);
        });
        let (size, scale, first) = ((size.width, size.height), scale_of(&window, self.args.scale), wish.is_none());
        // From here on nothing fails.
        let mut browser = match self.house.clone().and_then(|h| Some((h, wish.take()?))) {
            Some((house, wish)) => house.open(wish, size, scale),
            None => {
                let options = self.args.options.clone();
                self.args.options.saved = Saved::default();
                let browser = Browser::new(options, size, scale, waker);
                let house = browser.house();
                if !scripted {
                    house.stay();
                }
                self.house = Some(house);
                browser
            }
        };
        let now = Instant::now();
        if !scripted {
            browser.set_reduced_motion(lean_sys::reduces_motion());
            browser.set_dark_mode(window.theme() == Some(Theme::Dark));
            browser.set_checker(lean_window::Checker::of_system());
            #[cfg(target_os = "macos")]
            {
                let from = window.clone();
                browser.set_outlet(Some(std::rc::Rc::new(move |what, allowed, tell| lean_sys::drag_out(&*from, what, allowed, tell))));
            }
        }
        // What the application was started to open; `tick` takes it.
        #[cfg(target_os = "macos")]
        let handed = first && !scripted && lean_sys::has_url_to_open();
        #[cfg(not(target_os = "macos"))]
        let handed = false;
        #[cfg(target_os = "macos")]
        if first && !scripted {
            use winit::platform::macos::ActiveEventLoopExtMacOS;
            // It would make tabs of windows by itself.
            el.set_allows_automatic_window_tabbing(false);
            lean_sys::add_menus();
        }
        match &self.args.url {
            // It shows what it was opened for.
            _ if !first => {}
            // It comes on top of tabs that are there again.
            Some(input) => {
                let search = &self.args.options.search_url;
                // A relative path is a file if there is one.
                let file = std::fs::canonicalize(input)
                    .ok()
                    .map(|p| p.to_string_lossy().into_owned());
                let url = file
                    .as_deref()
                    .and_then(|f| lean_window::urlbar::interpret(f, search));
                let url = url.or_else(|| lean_window::urlbar::interpret(input, search));
                browser.open_tab(url.as_deref().unwrap_or("about:newtab"), false, now);
            }
            // There are the tabs from before.
            None if browser.tab_count().0 > 0 => {}
            None if !scripted && !handed => {
                let start = browser.start_page();
                browser.open_tab(start.as_deref().unwrap_or("about:newtab"), false, now);
            }
            None => {}
        }
        let period = period_of(&window).unwrap_or(Duration::from_micros(16_667));
        self.windows.push(Open {
            #[cfg(target_os = "macos")]
            reader,
            #[cfg(target_os = "macos")]
            buttons,
            window,
            surface,
            calm_at: None,
            #[cfg(feature = "gpu")]
            gpu,
            browser,
            title: String::new(),
            full: Full::No,
            #[cfg(target_os = "macos")]
            watch: None,
            down: 0.0,
            cursor: CursorIcon::Default,
            holds: false,
            drops: drops::Drops::default(),
            caret: None,
            period,
            frame_due: now,
        });
        Ok(())
    }

    /// Opens the other windows from before, behind the first one.
    fn create_waiting(&mut self, el: &ActiveEventLoop) {
        let Some(house) = self.house.clone() else { return };
        let mut any = false;
        while let Some(wish) = house.next_waiting() {
            any = true;
            self.create_more(el, wish);
        }
        if any && !self.windows.is_empty() {
            let first = self.windows.remove(0);
            first.window.focus_window();
            self.windows.push(first);
        }
    }

    /// Brings a tab that has left this window to the one that it was dropped on, or returns the
    /// one that it gets.
    fn drop_tab(&mut self, id: WindowId, tab: &Thrown, now: Instant) -> Option<Wish> {
        let forced = self.args.scale;
        let from = self.windows.iter().position(|o| o.window.id() == id)?;
        let giver = self.windows.get(from)?;
        // The left end, the top and the size of what is in a window, in points, and points for
        // each CSS px.
        let area = |o: &Open| {
            let scale = o.window.scale_factor();
            let at = o.window.inner_position().ok()?.to_logical::<f64>(scale);
            let size = o.window.inner_size().to_logical::<f64>(scale);
            Some((at, size, f64::from(scale_of(&o.window, forced)) / scale))
        };
        let point = match tab.at {
            Some((x, y)) => {
                let (at, _, by) = area(giver)?;
                Some((at.x + f64::from(x) * by, at.y + f64::from(y) * by))
            }
            None => None,
        };
        let to = match point {
            // The one that is seen there. If that is not a row of tabs, the tab gets a window.
            Some((x, y)) => self.windows.iter().enumerate().rev().find_map(|(i, o)| {
                let (at, size, by) = area(o).filter(|_| o.window.is_minimized() != Some(true))?;
                let (x, y) = (x - at.x, y - at.y);
                let inside = (0.0..size.width).contains(&x) && (0.0..size.height).contains(&y);
                inside.then_some((i, Some((x / by) as f32), y / by < f64::from(lean_window::ui::TABS)))
            }),
            None => self.windows.iter().enumerate().rev().find(|(_, o)| giver.browser.may_give_to(&o.browser)).map(|(i, _)| (i, None, true)),
        };
        if let Some((to, x, _)) = to.filter(|t| t.2 && t.0 != from) {
            if let Ok([giver, taker]) = self.windows.get_disjoint_mut([from, to]) {
                if giver.browser.hand_tab(tab, &mut taker.browser, x, now) {
                    taker.come_forward();
                }
            }
            return None;
        }
        let (x, y) = point?;
        // The pointer is on the tab there, too.
        let place = place_of(&giver.window).map(|p| Placement { x: x - 120.0, y: y - 17.0, ..p });
        self.windows.get_mut(from)?.browser.part_with(tab, place, now)
    }

    fn create_more(&mut self, el: &ActiveEventLoop, wish: Wish) {
        let mut wish = Some(wish);
        let Err(e) = self.create(el, &mut wish) else { return };
        eprintln!("leanium-window: cannot open another window: {e}");
        // A tab that was to have it has pages, and maybe what the user has typed there.
        let Some(wish) = wish else { return };
        match self.windows.iter_mut().rev().find(|o| o.browser.is_private() == wish.is_private()) {
            Some(o) => {
                o.browser.take_back(wish, Instant::now());
                o.come_forward();
            }
            None => {
                if let Some(house) = &self.house {
                    house.keep_unopened(wish);
                }
            }
        }
    }

    /// Closes a window; the program ends with the last one.
    fn close(&mut self, el: &ActiveEventLoop, id: WindowId) {
        if self.windows.len() < 2 {
            return el.exit();
        }
        self.keep_place();
        if let Some(at) = self.windows.iter().position(|o| o.window.id() == id) {
            let mut o = self.windows.remove(at);
            o.window.set_visible(false);
            if o.holds {
                // It would stand still for all other programs, too.
                let _ = o.window.set_cursor_grab(CursorGrabMode::None);
                o.window.set_cursor_visible(true);
            }
            o.browser.close();
        }
    }

    /// What macOS asks of the program, for the window in front.
    #[cfg(target_os = "macos")]
    fn serve(&mut self, el: &ActiveEventLoop, now: Instant) {
        for event in lean_sys::take_app_events() {
            match event {
                lean_sys::AppEvent::Bookmarks => {
                    if let Some(o) = self.windows.last_mut() {
                        o.browser.key(
                            &Key::Text("b".into()),
                            Mods {
                                meta: true,
                                alt: true,
                                ..Mods::default()
                            },
                            now,
                        );
                    }
                }
                lean_sys::AppEvent::DefaultAnswered { check_http } => {
                    if !cfg!(test) && check_http && self.runner.is_none() {
                        lean_sys::request_default_browser(true);
                    }
                    for o in &mut self.windows {
                        o.browser.refresh_default_browser(now);
                    }
                }
                lean_sys::AppEvent::Open(url) => {
                    // Other programs know nothing of private windows, so what they open is not for those.
                    let Some(house) = self.house.clone() else { continue };
                    let ordinary = |o: &&mut Open| o.browser.is_private() == house.is_private();
                    match self.windows.iter_mut().rev().find(ordinary) {
                        Some(o) => {
                            o.browser.leave_fullscreen();
                            o.browser.open_tab(&url, false, now);
                            o.come_forward();
                        }
                        None => self.create_more(el, Wish::to(&url)),
                    }
                }
                // Who asks twice means it.
                lean_sys::AppEvent::Quit if self.quitting => return el.exit(),
                lean_sys::AppEvent::Quit => self.quitting = true,
                lean_sys::AppEvent::Shortcut { key, shift } => {
                    let Some(o) = self.windows.last_mut() else { continue };
                    if !mac::shortcut(&mut o.browser, key, shift, now) {
                        let id = o.window.id();
                        self.close(el, id);
                    }
                }
            }
        }
    }

    /// Asks the windows one by one whether they may be closed, the one in front first. Returns
    /// whether all of them have agreed. If one stays, all do.
    fn may_quit(&mut self, now: Instant) -> bool {
        for o in self.windows.iter_mut().rev() {
            if o.browser.wants_quit() {
                continue;
            }
            if o.browser.is_asking() {
                self.asks = Some(o.window.id());
                return false;
            }
            // One that was asked and does not ask any more has been kept by its page.
            let stays = self.asks == Some(o.window.id());
            if !stays && o.browser.may_quit(now) {
                continue;
            }
            // A page is asked, and may ask the user; or he is told of something.
            if !stays {
                o.come_forward();
            }
            if o.browser.is_asking() {
                self.asks = Some(o.window.id());
                return false;
            }
            (self.quitting, self.restarts, self.asks) = (false, false, None);
            self.windows.iter_mut().for_each(|o| o.browser.stay_open());
            return false;
        }
        true
    }

    fn draw(&mut self, id: WindowId) -> Result<(), String> {
        let Some(o) = self.windows.iter_mut().find(|o| o.window.id() == id) else {
            return Ok(());
        };
        let size = o.window.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else {
            return Ok(());
        };
        let started = Instant::now();
        o.browser.resize(
            (size.width, size.height),
            scale_of(&o.window, self.args.scale),
            started,
        );
        #[cfg(feature = "gpu")]
        if let Some(gpu) = &mut o.gpu {
            if o.browser.draw_gpu(gpu, started)? {
                presented(&mut self.drawn);
            }
        }
        if let Some(surface) = &mut o.surface {
            if surface.draw(&mut o.browser, &o.window, (w, h), started)? {
                presented(&mut self.drawn);
                o.calm_at = Some(started + CALM);
            }
        }
        o.browser.frame_done(started, Instant::now(), o.period);
        // Keep the beat of the display unless this frame was late.
        o.frame_due = (o.frame_due + o.period).max(started + o.period / 2);
        Ok(())
    }

    /// Handles everything that is due, then decides how long to sleep.
    fn tick(&mut self, el: &ActiveEventLoop) -> Result<(), String> {
        let now = Instant::now();
        let asking = self.asked.is_none_or(|t| now >= t + ASKING);
        if asking {
            self.keep_place();
        }
        #[cfg(target_os = "macos")]
        if self.runner.is_none() {
            self.serve(el, now);
            if el.exiting() {
                return Ok(());
            }
        }
        // The window is awake already; nobody wakes it for this. Scripts say it
        // themselves.
        if self.runner.is_none() && asking {
            self.asked = Some(now);
            let less = lean_sys::reduces_motion();
            for o in &mut self.windows {
                o.browser.set_reduced_motion(less);
                o.browser.set_dark_mode(o.window.theme() == Some(Theme::Dark));
                // It may be on another display by now.
                o.period = period_of(&o.window).unwrap_or(o.period);
            }
        }
        if self.escape.swap(false, Ordering::Relaxed) {
            self.windows.iter_mut().for_each(|o| o.browser.escape_seen());
        }
        let ids: Vec<WindowId> = self.windows.iter().map(|o| o.window.id()).collect();
        let (mut wake, mut wishes, mut thrown) = (None, Vec::new(), Vec::new());
        for id in ids {
            let Some(o) = self.windows.iter_mut().find(|o| o.window.id() == id) else { continue };
            let mut own = Around { args: &self.args, proxy: &self.proxy, escape: &self.escape, runner: &mut self.runner, mods: self.mods, quitting: self.quitting };
            let (keep, at) = o.tick(&mut own)?;
            if o.browser.take_tab_focus() {
                o.come_forward();
            }
            wishes.extend(o.browser.take_wish());
            thrown.extend(o.browser.take_thrown().map(|t| (id, t)));
            wake = [wake, at].into_iter().flatten().min();
            if !keep {
                self.close(el, id);
                if el.exiting() {
                    return Ok(());
                }
            }
        }
        #[cfg(target_os = "macos")]
        lean_sys::ask_before_quitting(self.runner.is_none() && self.windows.iter().any(|o| o.browser.minds_quitting()));
        if self.runner.is_none() && self.house.as_ref().is_some_and(|h| h.takes_restart()) {
            (self.quitting, self.restarts) = (true, true);
        }
        // All pages have agreed to the windows being closed.
        if self.quitting && self.may_quit(now) {
            el.exit();
            return Ok(());
        }
        for (id, tab) in thrown {
            wishes.extend(self.drop_tab(id, &tab, now));
            wake = Some(now);
        }
        for wish in wishes {
            self.create_more(el, wish);
            // It has not said yet when it wants to be woken.
            wake = Some(now);
        }
        if let Some(at) = self.drawn.filter(|_| self.trial.is_some()).map(|t| t + PROBATION) {
            if now >= at {
                self.runs_well();
            } else {
                wake = Some(wake.map_or(at, |w| w.min(at)));
            }
        }
        el.set_control_flow(wake.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
        Ok(())
    }

    /// The version before this one is not needed any more. It is much to delete.
    fn runs_well(&mut self) -> Option<std::thread::JoinHandle<()>> {
        let trial = self.trial.take()?;
        std::thread::Builder::new().name("updates".into()).spawn(move || trial.well()).ok()
    }

    fn fail(&mut self, el: &ActiveEventLoop, message: &str, code: u8) {
        eprintln!("leanium-window: {message}");
        self.exit = code;
        el.exit();
    }
}

/// What a window needs of the program.
struct Around<'a> {
    args: &'a Args,
    proxy: &'a EventLoopProxy<Wake>,
    escape: &'a Arc<AtomicBool>,
    runner: &'a mut Option<Runner>,
    mods: Mods,
    quitting: bool,
}

impl Open {
    /// The user is to look at it.
    fn come_forward(&self) {
        self.window.set_minimized(false);
        self.window.focus_window();
    }

    /// In full screen the menu bar comes when the pointer is at the top.
    #[cfg(target_os = "macos")]
    fn make_room(&mut self) {
        let down = mac::room_for_menus(&self.browser, &self.window, self.down);
        if down != self.down && self.surface.as_mut().is_some_and(|s| s.move_down(down)) {
            self.down = down;
            self.browser.reveal_toolbar(down > 0.0, Instant::now());
        }
    }

    /// Handles everything that is due in this window. Returns whether it stays, and when to come
    /// again.
    fn tick(&mut self, app: &mut Around) -> Result<(bool, Option<Instant>), String> {
        let o = self;
        let mut now = Instant::now();
        let hovering = o.drops.serve(&mut o.browser, &o.window, scale_of(&o.window, app.args.scale), o.down, app.mods, now);
        // A moving page is advanced once per frame.
        if !o.browser.moving() || now >= o.frame_due {
            o.browser.update(now);
            if o.browser.take_service_focus() {
                o.come_forward();
            }
        }
        #[cfg(target_os = "macos")]
        if !cfg!(test)
            && o.browser.take_default_request()
            && app.runner.is_none()
            && o.window.has_focus()
        {
            lean_sys::request_default_browser(false);
        }
        if o.browser.open_notification(now) {
            o.come_forward();
        }
        #[cfg(target_os = "macos")]
        if o.reader.as_mut().is_some_and(|r| !r.serve(&mut o.browser, now)) {
            return Ok((false, None));
        }
        // All pages have agreed to the window being closed. If all windows are, it waits for them.
        if o.browser.wants_quit() && !app.quitting {
            return Ok((false, None));
        }
        let mut wake = hovering;
        if let Some(r) = app.runner {
            loop {
                now = Instant::now();
                match r.step(&mut o.browser, now, o.period)? {
                    Step::Done => return Ok((false, None)),
                    Step::Resize(w, h) => {
                        let s = app.args.scale.map_or(o.window.scale_factor(), f64::from);
                        let size =
                            PhysicalSize::new((f64::from(w) * s) as u32, (f64::from(h) * s) as u32);
                        if let Some(size) = o.window.request_inner_size(size) {
                            o.browser.resize(
                                (size.width, size.height),
                                scale_of(&o.window, app.args.scale),
                                now,
                            );
                        }
                    }
                    Step::Wait(at) => {
                        wake = Some(at);
                        break;
                    }
                }
            }
        }
        #[cfg(target_os = "macos")]
        if let Some(lean_window::Print { title, sheets }) = o.browser.take_print() {
            let sizes = sheets.sizes().to_vec();
            if !lean_sys::print_sheets(&o.window, &title, sizes, Box::new(move |sheet, size| sheets.draw(sheet, size))) {
                o.browser.print_failed();
            }
        }
        #[cfg(target_os = "macos")]
        o.browser.tend_security_key(&o.window, now);
        #[cfg(target_os = "macos")]
        if let Some(share) = o.browser.take_share() {
            // The window can have another scale than the display.
            let by = f64::from(scale_of(&o.window, app.args.scale)) / o.window.scale_factor();
            let at = (f64::from(share.at.0) * by, f64::from(share.at.1) * by + o.down);
            let text = if share.text.is_empty() { &share.title } else { &share.text };
            let (done, proxy) = (share.done.clone(), app.proxy.clone());
            let tell = move |chosen| {
                *done.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(chosen);
                let _ = proxy.send_event(Wake);
            };
            if !lean_sys::share(&o.window, at, text, &share.url, Box::new(tell.clone())) {
                tell(false);
            }
        }
        #[cfg(target_os = "macos")]
        if o.down > 0.0 && o.browser.fullscreen().is_some() {
            o.make_room();
        }
        #[cfg(target_os = "macos")]
        mac::fit_row(&mut o.browser, &o.window, o.buttons.as_ref(), scale_of(&o.window, app.args.scale));
        let title = o.browser.window_title();
        if title != o.title {
            o.window.set_title(&title);
            o.title = title;
        }
        #[cfg(target_os = "macos")]
        if o.browser.fullscreen().is_none() || app.runner.is_some() {
            o.watch = None;
        } else if o.watch.is_none() {
            let (escape, proxy) = (app.escape.clone(), app.proxy.clone());
            o.watch = lean_sys::watch_escape(Box::new(move || {
                escape.store(true, Ordering::Relaxed);
                let _ = proxy.send_event(Wake);
            }));
        }
        // The user can leave with the window as well.
        let there = o.window.fullscreen().is_some();
        o.browser.set_window_fullscreen(there, now);
        if matches!(o.full, Full::There | Full::Was) && !there {
            o.browser.leave_fullscreen();
        }
        if matches!(o.full, Full::Goes(at) if !there && now >= at + PATIENCE) {
            // The system does not let it.
            o.browser.leave_fullscreen();
        }
        match (o.browser.fullscreen().is_some(), o.full) {
            // A script never takes the screen.
            (true, Full::No) if app.runner.is_some() => {}
            (true, Full::No) if there => o.full = Full::Was,
            (true, Full::No) => {
                o.window.set_fullscreen(Some(Fullscreen::Borderless(None)));
                o.full = Full::Goes(now);
            }
            (true, Full::Goes(_)) if there => o.full = Full::There,
            (false, Full::Goes(_) | Full::There) => {
                o.window.set_fullscreen(None);
                o.full = Full::No;
                if o.caret.take().is_some() {
                    // The input method forgets what it was at. It is let in again
                    // below.
                    o.window.set_ime_allowed(false);
                }
            }
            (false, Full::Was) => o.full = Full::No,
            _ => {}
        }
        let caret = o.browser.takes_text().then(|| o.browser.caret());
        if caret != o.caret {
            if caret.is_some() != o.caret.is_some() {
                o.window.set_ime_allowed(caret.is_some());
            }
            if let Some(r) = caret {
                // The window can have another scale than the display.
                let by = f64::from(scale_of(&o.window, app.args.scale)) / o.window.scale_factor();
                let at = LogicalPosition::new(f64::from(r.x) * by, f64::from(r.y) * by + o.down);
                o.window.set_ime_cursor_area(at, LogicalSize::new(f64::from(r.width) * by, f64::from(r.height) * by));
            }
            o.caret = caret;
        }
        let cursor = icon(o.browser.cursor());
        if cursor != o.cursor {
            o.window.set_cursor(cursor);
            o.cursor = cursor;
        }
        // A script never takes the pointer.
        let holds = app.runner.is_none() && o.browser.holds_pointer();
        if holds != o.holds {
            let grab = if holds { CursorGrabMode::Locked } else { CursorGrabMode::None };
            if o.window.set_cursor_grab(grab).is_ok() || !holds {
                o.window.set_cursor_visible(!holds);
                o.holds = holds;
            } else {
                o.browser.leave_fullscreen();
            }
        }
        if o.browser.needs_frame() {
            if now >= o.frame_due {
                o.window.request_redraw();
            } else {
                wake = Some(wake.map_or(o.frame_due, |w| w.min(o.frame_due)));
            }
        }
        if let Some(at) = o.browser.next_wakeup(now) {
            let at = at.max(o.frame_due);
            wake = Some(wake.map_or(at, |w| w.min(at)));
        }
        if o.calm_at.take_if(|at| now >= *at).is_some() {
            if let Some(s) = &mut o.surface {
                s.rest();
            }
        }
        Ok((true, [wake, o.calm_at].into_iter().flatten().min()))
    }
}

/// The pointer shapes of CSS and of the window library have the same names.
fn icon(cursor: Cursor) -> CursorIcon {
    let name = format!("{cursor:?}");
    let mut css = String::new();
    for (i, c) in name.char_indices() {
        if c.is_ascii_uppercase() && i > 0 {
            css.push('-');
        }
        css.push(c.to_ascii_lowercase());
    }
    css.parse().unwrap_or(CursorIcon::Default)
}

/// The sign of a key alone, whatever is held with it.
fn bare_key(event: &winit::event::KeyEvent) -> Option<Key> {
    use winit::platform::modifier_supplement::KeyEventExtModifierSupplement as _;
    match event.key_without_modifiers() {
        WinitKey::Character(c) => Some(Key::Text(c.to_string())),
        _ => None,
    }
}

/// What the key at this place writes on an American keyboard, if that is a letter or a digit.
fn physical_key_char(key: PhysicalKey) -> Option<char> {
    let PhysicalKey::Code(code) = key else { return None };
    // `KeyA` and `Digit1`.
    let name = format!("{code:?}");
    let sign = name.strip_prefix("Key").or_else(|| name.strip_prefix("Digit"))?;
    let mut signs = sign.chars();
    signs.next().filter(|_| signs.next().is_none()).map(|c| c.to_ascii_lowercase())
}

fn key_of(key: &WinitKey) -> Option<Key> {
    Some(match key {
        WinitKey::Character(c) => Key::Text(c.to_string()),
        WinitKey::Named(n) => match n {
            NamedKey::Space => Key::Text(" ".into()),
            NamedKey::Enter => Key::Enter,
            NamedKey::Escape => Key::Escape,
            NamedKey::Tab => Key::Tab,
            NamedKey::Backspace => Key::Backspace,
            NamedKey::Delete => Key::Delete,
            NamedKey::ArrowLeft => Key::Left,
            NamedKey::ArrowRight => Key::Right,
            NamedKey::ArrowUp => Key::Up,
            NamedKey::ArrowDown => Key::Down,
            NamedKey::Home => Key::Home,
            NamedKey::End => Key::End,
            NamedKey::PageUp => Key::PageUp,
            NamedKey::PageDown => Key::PageDown,
            NamedKey::Shift => Key::Shift,
            NamedKey::Control => Key::Control,
            NamedKey::Alt => Key::Alt,
            NamedKey::Super => Key::Meta,
            NamedKey::F5 => Key::F(5),
            NamedKey::F12 => Key::F(12),
            _ => return None,
        },
        _ => return None,
    })
}

impl ApplicationHandler<Wake> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.windows.is_empty() {
            match self.create(el, &mut None) {
                Ok(()) => self.create_waiting(el),
                Err(e) => self.fail(el, &format!("cannot open a window: {e}"), 3),
            }
        }
    }

    fn new_events(&mut self, _: &ActiveEventLoop, _: StartCause) {}

    fn user_event(&mut self, _: &ActiveEventLoop, _: Wake) {}

    /// The system tells of the mouse twice: this is how far it was moved, also when the pointer
    /// stays where it is.
    fn device_event(&mut self, _: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        if let DeviceEvent::MouseMotion { delta } = event {
            if let Some(o) = self.windows.iter_mut().find(|o| o.holds) {
                o.browser.pointer_pushed(delta);
            }
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if let WindowEvent::RedrawRequested = event {
            if let Err(e) = self.draw(id) {
                self.fail(el, &format!("cannot draw: {e}"), 3);
            }
            return;
        }
        let forced = self.args.scale;
        // This may be the key itself.
        if self.escape.swap(false, Ordering::Relaxed) {
            self.windows.iter_mut().for_each(|o| o.browser.escape_seen());
        }
        if let WindowEvent::Focused(true) = event {
            if let Some(at) = self.windows.iter().position(|o| o.window.id() == id) {
                let front = self.windows.remove(at);
                self.windows.push(front);
            }
        }
        let Some(o) = self.windows.iter_mut().find(|o| o.window.id() == id) else { return };
        #[cfg(target_os = "macos")]
        if self.runner.is_none()
            && matches!(event, WindowEvent::CursorMoved { .. } | WindowEvent::CursorLeft { .. } | WindowEvent::Focused(_) | WindowEvent::Resized(_))
        {
            o.make_room();
        }
        let b = &mut o.browser;
        let now = Instant::now();
        let scale = scale_of(&o.window, forced);
        let mut keep = true;
        match event {
            WindowEvent::CloseRequested => keep = !b.may_close(now),
            WindowEvent::Focused(on) => {
                b.set_in_front(on);
                #[cfg(target_os = "macos")]
                if on {
                    b.refresh_default_browser(now);
                }
                #[cfg(target_os = "macos")]
                if let Some(r) = &mut o.reader {
                    r.set_focused(on);
                }
                if on {
                    // The user may come from the settings of the system.
                    self.asked = None;
                }
            }
            WindowEvent::Occluded(true) => {
                if let Some(s) = &mut o.surface {
                    s.rest();
                }
            }
            WindowEvent::Resized(s) => b.resize((s.width, s.height), scale, now),
            WindowEvent::ScaleFactorChanged { .. } => {
                let s = o.window.inner_size();
                b.resize((s.width, s.height), scale, now);
            }
            WindowEvent::ModifiersChanged(m) => {
                let s = m.state();
                self.mods = Mods {
                    shift: s.shift_key(),
                    ctrl: s.control_key(),
                    alt: s.alt_key(),
                    meta: s.super_key(),
                };
            }
            // While a script runs, only the script operates the browser.
            _ if self.runner.is_some() => {}
            // A scripted window may well be behind others.
            WindowEvent::Occluded(on) => b.set_covered(on),
            // Of the system, so it is the same for all of them.
            WindowEvent::ThemeChanged(theme) => self.windows.iter_mut().for_each(|o| o.browser.set_dark_mode(theme == Theme::Dark)),
            WindowEvent::KeyboardInput { event, is_synthetic, .. } => {
                // Shortcuts go by the key; text goes by what it produces.
                let typed = event
                    .text
                    .as_ref()
                    .filter(|t| !t.chars().any(char::is_control));
                // With Control and Option it is the key that counts, not the
                // sign it would write (`accesskey`).
                let bare = (self.mods.ctrl && self.mods.alt).then(|| bare_key(&event)).flatten();
                let key = match (&event.logical_key, typed) {
                    _ if bare.is_some() => bare,
                    (WinitKey::Character(_) | WinitKey::Dead(_), Some(t))
                        if !self.mods.primary() =>
                    {
                        Some(Key::Text(t.to_string()))
                    }
                    (k, _) => key_of(k),
                };
                if let (Some(k), ElementState::Pressed) = (&key, event.state) {
                    self.held.insert(event.physical_key, k.clone());
                }
                if event.state == ElementState::Pressed {
                    let bare = match bare_key(&event) {
                        Some(Key::Text(t)) => Some(t),
                        // With Option it writes another space.
                        _ => (event.physical_key == PhysicalKey::Code(KeyCode::Space)).then(|| " ".to_owned()),
                    };
                    b.name_key(bare, physical_key_char(event.physical_key));
                }
                match (key, event.state) {
                    (Some(k), ElementState::Pressed) if event.repeat || is_synthetic => keep = b.key_again(&k, self.mods, now),
                    (Some(k), ElementState::Pressed) => keep = b.key(&k, self.mods, now),
                    (None, ElementState::Pressed) if !event.repeat && !is_synthetic => b.silent_key(self.mods, now),
                    (Some(k), ElementState::Released) => {
                        let pressed = self.held.remove(&event.physical_key);
                        b.release(pressed.as_ref().unwrap_or(&k), &k, self.mods);
                    }
                    _ => {}
                }
            }
            WindowEvent::HoveredFile(path) => o.drops.hover(path),
            WindowEvent::HoveredFileCancelled => o.drops.leave(),
            WindowEvent::DroppedFile(path) => o.drops.drop(path),
            WindowEvent::Ime(Ime::Preedit(text, caret)) => b.compose(&text, caret.map(|c| c.1), now),
            WindowEvent::Ime(Ime::Commit(text)) => b.composed(&text, now),
            WindowEvent::CursorMoved { position, .. } => {
                let y = position.y - o.down * o.window.scale_factor();
                b.pointer_moved(position.x as f32 / scale, y as f32 / scale);
            }
            WindowEvent::CursorLeft { .. } => b.pointer_left(),
            WindowEvent::MouseInput { state, button, .. } => match (button, state) {
                (MouseButton::Left, ElementState::Pressed) => {
                    // It may close a list first; the window is moved all the same.
                    #[cfg(target_os = "macos")]
                    let on_row = b.is_on_title_row();
                    keep = b.pointer_pressed(self.mods, now);
                    #[cfg(target_os = "macos")]
                    if on_row {
                        mac::press_row(&o.window);
                    }
                }
                (MouseButton::Left, ElementState::Released) => {
                    b.pointer_released(self.mods.primary(), now)
                }
                (MouseButton::Middle, ElementState::Pressed) => b.middle_pressed(now),
                (MouseButton::Middle, ElementState::Released) => b.pointer_released(true, now),
                (MouseButton::Right, state) => b.secondary(state == ElementState::Pressed, self.mods, now),
                (MouseButton::Back, ElementState::Pressed) => b.traverse(-1, now),
                (MouseButton::Forward, ElementState::Pressed) => b.traverse(1, now),
                _ => {}
            },
            WindowEvent::PinchGesture { delta, phase, .. } => b.pinch(delta as f32, phase_of(phase), now),
            WindowEvent::DoubleTapGesture { .. } => b.smart_zoom(now),
            WindowEvent::MouseWheel { delta, phase, .. } => match delta {
                // The system sends the momentum of a trackpad as more events, with phases of its own.
                MouseScrollDelta::PixelDelta(p) => {
                    b.scroll_phase(-p.x as f32 / scale, -p.y as f32 / scale, phase_of(phase), now)
                }
                MouseScrollDelta::LineDelta(x, y) => b.scroll_lines(-x, -y, now),
            },
            _ => {}
        }
        if !keep {
            self.close(el, id);
        }
    }

    /// On some systems the process ends right after this.
    fn exiting(&mut self, _: &ActiveEventLoop) {
        let confirmed = self.exit == 0 && probation_over(self.drawn, Instant::now());
        // First of all: who logs out does not wait for the rest, and this is no crash.
        if let Some(trial) = self.trial.as_ref().filter(|_| self.exit == 0) {
            trial.ends();
        }
        self.keep_place();
        if let Some(house) = &self.house {
            house.quit();
            if self.restarts {
                house.comes_again();
            }
        }
        // The network and the disk may be slow; that need not be seen.
        self.windows.iter().for_each(|o| o.window.set_visible(false));
        // The list of tabs knows them in this order.
        self.windows.iter_mut().for_each(|o| o.browser.close());
        // Time spent closing the windows does not count towards probation.
        if confirmed {
            if let Some(work) = self.runs_well() {
                let _ = work.join();
            }
        }
        if self.restarts {
            updates::start_again(&self.args.again);
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if el.exiting() {
            return;
        }
        if let Err(e) = self.tick(el) {
            self.fail(el, &e, 1);
        }
    }
}

fn main() -> ExitCode {
    lean_sys::configure_allocator();
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) if e.is_empty() => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("leanium-window: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let mut args = args;
    // Before anything is opened: it may go on as another version. It is held until the end.
    let plain = args.script.is_none() && !args.clear_data && !args.clear_passwords;
    let mut stay = match updates::begin(plain, &args.again) {
        Ok(stay) => stay,
        Err(e) => {
            eprintln!("leanium-window: {e}");
            return ExitCode::FAILURE;
        }
    };
    let trial = stay.as_mut().and_then(Stay::trial);
    if trial.is_some() {
        // If it crashes now, the old version comes back, and not this one.
        args.options.recovery = None;
    }
    if args.recovered {
        args.options.saved = Saved::receive(std::io::stdin().lock());
    }
    // It takes a moment, which nothing has to wait for this way.
    lean_paint::find_fonts();
    args.options.profile = match open_profile(&args) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("leanium-window: {e}");
            return ExitCode::from(2);
        }
    };
    // A fallback window cannot confirm the update, even on a clean exit.
    if trial.is_some() && !profile_ready(args.incognito, args.options.profile.as_ref().map(Profile::mode)) {
        eprintln!("leanium-window: the update could not open a writable profile");
        return ExitCode::FAILURE;
    }
    // Someone who starts it twice, or two versions of it, would lose what the
    // second one should have kept.
    #[cfg(target_os = "macos")]
    if plain && !args.offscreen && args.profile.is_none() && args.options.profile.as_ref().is_some_and(|p| p.mode() == ProfileMode::ReadOnly) {
        let goes_on = lean_sys::ask_early(
            "Leanium is already open",
            "Another copy of Leanium is using your profile. If you go on, this one keeps nothing: no history, no logins, no downloads list. To use this one, quit the other first.",
            ["Quit", "Open Without Saving"],
        );
        if !goes_on {
            return ExitCode::SUCCESS;
        }
    }
    if args.clear_data || args.clear_passwords {
        let Some(profile) = args.options.profile.take() else { return ExitCode::from(1) };
        if args.clear_passwords {
            if let Err(e) = profile.remove_secrets(lean_window::PASSWORDS) {
                eprintln!("leanium-window: cannot delete the passwords: {e}");
                return ExitCode::from(1);
            }
            if !args.clear_data {
                return ExitCode::SUCCESS;
            }
        }
        let client = Client::new(ClientConfig { profile: Some(profile), ..ClientConfig::default() });
        let done = lean_shell::clear_data(&client, ClearWhat::All, None).and(lean_window::downloads::forget_saved(client.profile()));
        // They were in the databases.
        let _ = client.profile().remove_own(lean_window::SHELVED);
        client.profile().flush();
        return match done {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("leanium-window: cannot delete browsing data: {e}");
                ExitCode::from(1)
            }
        };
    }
    if args.offscreen {
        let script = args.script.unwrap_or_default();
        return match offscreen::run(args.options, args.size, args.scale.unwrap_or(1.0), script) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("leanium-window: {e}");
                ExitCode::from(1)
            }
        };
    }
    // A script drives the window in tests, which are not to be heard.
    if args.script.is_none() {
        lean_sys::desktop::enable();
        lean_shell::use_sound();
    }
    let mut builder = EventLoop::<Wake>::with_user_event();
    #[cfg(target_os = "macos")]
    if args.script.is_some() {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        builder.with_activation_policy(ActivationPolicy::Accessory);
        builder.with_activate_ignoring_other_apps(false);
    }
    let el = match builder.build() {
        Ok(el) => el,
        Err(e) => {
            eprintln!("leanium-window: cannot open a window: {e}");
            return ExitCode::from(3);
        }
    };
    #[cfg(target_os = "macos")]
    if args.script.is_none() {
        let proxy = el.create_proxy();
        let wake = move || {
            // Fails only when the event loop has ended.
            let _ = proxy.send_event(Wake);
        };
        if !lean_sys::watch_app(Box::new(wake)) {
            eprintln!("leanium-window: what the system asks to open does not arrive");
        }
    }
    let mut app = App {
        proxy: el.create_proxy(),
        held: HashMap::new(),
        escape: Arc::default(),
        runner: args.script.take().map(Runner::new),
        args,
        windows: Vec::new(),
        house: None,
        quitting: false,
        restarts: false,
        trial,
        drawn: None,
        asks: None,
        mods: Mods::default(),
        asked: None,
        place: None,
        exit: 0,
    };
    if let Err(e) = el.run_app(&mut app) {
        eprintln!("leanium-window: {e}");
        return ExitCode::from(3);
    }
    ExitCode::from(app.exit)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_slow_first_draw_does_not_count_towards_probation() {
        let started = super::Instant::now() - super::PROBATION;
        let mut drawn = None;
        super::presented(&mut drawn);
        let first = drawn.unwrap();
        assert!(first.duration_since(started) >= super::PROBATION);
        assert!(!super::probation_over(drawn, first));
        super::presented(&mut drawn);
        assert_eq!(drawn, Some(first));
    }

    #[test]
    fn a_regular_trial_needs_a_writable_profile() {
        use super::{profile_ready, ProfileMode};
        assert!(!profile_ready(false, None));
        assert!(!profile_ready(false, Some(ProfileMode::ReadOnly)));
        assert!(profile_ready(false, Some(ProfileMode::ReadWrite)));
        assert!(profile_ready(true, None));
    }

    #[test]
    fn first_frame_does_not_confirm_an_update() {
        let first = super::Instant::now();
        assert!(!super::probation_over(None, first));
        assert!(!super::probation_over(Some(first), first + super::Duration::from_secs(9)));
        assert!(super::probation_over(Some(first), first + super::PROBATION));
    }

    #[test]
    fn languages_are_selected_before_the_script_is_parsed() {
        assert_eq!(super::window_options().languages, lean_sys::languages());
    }

    #[test]
    fn the_profile_of_the_user() {
        // Only the path; opening it would touch the real one.
        let dir = super::default_profile().unwrap();
        assert!(dir.is_absolute() && dir.ends_with("Default"), "{dir:?}");
        assert!(dir.to_string_lossy().to_lowercase().contains("leanium"), "{dir:?}");
    }
}
