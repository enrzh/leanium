//! `leanium-page`: the process of one page, fenced in, started by
//! `leanium-window --page-processes`. It gets the socket to the browser as its
//! standard input, puts up the fence, and only then takes the document.
//!
//! It shows still pictures: the first scripts run, then nothing goes on. There
//! is no network, no profile and no input. See `lean_ipc::still`.
#![forbid(unsafe_code)]

use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lean_ipc::control::{self, Control, FromBrowser, FromHelper, Role, Sent};
use lean_ipc::scene::{Head, News, Pixels, MAX_PIECE};
use lean_ipc::still::{Down, Laid, Open, Up, Window, BUILD, MAX_DOCUMENT, MAX_HEIGHT, MAX_WIDTH};
use lean_ipc::{Port, Receiver, SendError};
use lean_layout::View;
use lean_net::{Client, ClientConfig};
use lean_paint::{Color, DecodedImages, DeviceRect, RasterAssets, Rasterizer, Rect};
use lean_shell::session::{Arrived, Cancel, Command, PageSession, SessionOptions, Whole};
use lean_shell::Viewport;
use lean_window::scene::{row_area, Geometry};
use lean_window::tiles::TILE;

/// How long the browser may not read.
const PATIENCE: Duration = Duration::from_secs(10);
/// Time for timers before the page is shown as it is.
const SETTLE: Duration = Duration::from_millis(500);
const GLYPHS: usize = 1 << 20;
const IMAGES: usize = 16 << 20;

fn main() -> ExitCode {
    match serve() {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("leanium-page: {why}");
            ExitCode::FAILURE
        }
    }
}

fn told<E: std::fmt::Display>(error: E) -> String {
    error.to_string()
}

/// The next message; `None` if there will be none, or nothing more is wanted.
fn next(from: &mut Receiver) -> Result<Option<Down>, String> {
    loop {
        let Some(envelope) = from.next::<FromBrowser<Down>>().map_err(told)? else { return Ok(None) };
        match envelope.message {
            Sent::Control(Control::Stop) => return Ok(None),
            Sent::Control(_) => {}
            Sent::Own(message) => return Ok(Some(message)),
        }
    }
}

/// Sends, and waits for room if there is none.
fn send(port: &Port, about: u64, message: Up) -> Result<(), String> {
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
    control::begin(&port, &mut from, BUILD, |welcome| {
        if welcome.role != Role::Page {
            return Err("this program only shows pages".into());
        }
        lean_sys::confine_page().map_err(told)
    })
    .map_err(told)?;

    // Behind the fence from here on.
    let open = match next(&mut from)? {
        Some(Down::Open(open)) => open,
        Some(_) => return Err("no document to begin with".into()),
        None => return Ok(()),
    };
    let length = open.length as usize;
    if length > MAX_DOCUMENT {
        return Err("the document is too large".into());
    }
    let mut bytes = Vec::with_capacity(length);
    while bytes.len() < length {
        match next(&mut from)? {
            Some(Down::Data(data)) if !data.is_empty() && data.len() <= length - bytes.len() => bytes.extend_from_slice(&data),
            Some(_) => return Err("not the bytes of the document".into()),
            None => return Ok(()),
        }
    }
    show(open, bytes, &port, &mut from)
}

fn viewport(window: Window) -> Viewport {
    Viewport { width: window.width, height: window.height, device_pixel_ratio: window.scale }
}

fn show(open: Open, bytes: Vec<u8>, port: &Port, from: &mut Receiver) -> Result<(), String> {
    let mut window = open.window;
    let mut options = SessionOptions::default();
    options.load.viewport = viewport(window);
    options.load.load_images = open.images;
    options.dark = open.dark;
    // Without a profile; behind the fence it reaches nothing but `data:` URLs.
    let client = Arc::new(Client::new(ClientConfig::default()));
    let whole = Whole { url: open.url, kind: open.kind, charset: open.charset, headers: open.headers, bytes };
    let mut arrived = Arrived::from_whole(&client, whole, options)?;
    let cancel = Cancel::default();
    let mut session = PageSession::open(&mut arrived, None, None, true, &cancel).ok_or("cancelled")?;
    let rasterizer = Rasterizer::new(GLYPHS, DecodedImages::new(IMAGES));
    settle(&mut session);
    let mut laid = measure(&session, window);
    send(port, 0, Up::Laid(laid.clone()))?;
    while let Some(message) = next(from)? {
        match message {
            Down::Row(row) => paint(&session, &rasterizer, window, &laid, row, port)?,
            Down::Resize(to) => {
                window = to;
                session.command(Command::Resize(viewport(window)), Instant::now());
                settle(&mut session);
                laid = measure(&session, window);
                send(port, 0, Up::Laid(laid.clone()))?;
            }
            Down::Open(_) | Down::Data(_) => return Err("a second document".into()),
        }
    }
    Ok(())
}

/// Runs what is due soon, and makes the layout.
fn settle(session: &mut PageSession<'_>) {
    let end = Instant::now() + SETTLE;
    loop {
        let now = Instant::now();
        match session.wake_at(now) {
            Some(at) if at < end && now < end => {
                std::thread::sleep(at.saturating_duration_since(now));
                session.run(Instant::now());
            }
            _ => break,
        }
    }
    session.refresh();
    // There is nobody to take them yet.
    session.take_updates();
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
        title: session.title().to_owned(),
    }
}

/// Paints a row of tiles in one piece and sends it.
fn paint(session: &PageSession<'_>, rasterizer: &Rasterizer, window: Window, laid: &Laid, row: u32, port: &Port) -> Result<(), String> {
    let about = u64::from(row) + 1;
    let (width, all) = laid.content;
    let height = all.saturating_sub(row.saturating_mul(TILE)).min(TILE);
    let geometry = Geometry { content: laid.content, scale: window.scale, shift: 0 };
    let recorded = (height > 0).then(|| {
        let area = row_area(&geometry, row);
        let view = View { viewport: Rect::new(0.0, 0.0, window.width, window.height), clip: area, fixed: false };
        session.paint(|result, fonts, images| {
            let mut list = result.display_view(fonts, &view);
            session.nest_frames(&mut list);
            let assets = RasterAssets::new(&list, fonts, images);
            (list, assets)
        })
    });
    let [_, r, g, b] = laid.background.to_be_bytes();
    let pixmap = recorded.flatten().and_then(|(list, assets)| {
        let region = DeviceRect { x: 0, y: 0, width, height };
        rasterizer.render_region(&list, &assets, window.scale, Color::rgb(r, g, b), region).ok()
    });
    let Some(pixmap) = pixmap else { return send(port, about, Up::Picture(News::Nothing)) };
    send(port, about, Up::Picture(News::Head(Head { size: (width, height), pixels: Pixels::Plain })))?;
    for piece in pixmap.data().chunks(MAX_PIECE) {
        send(port, about, Up::Picture(News::Piece(piece.to_vec())))?;
    }
    Ok(())
}
