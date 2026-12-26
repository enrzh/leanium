//! What plays, for the system: in its list of what plays now, with the keys of the keyboard and
//! of headphones that are for that; and a film in a small window above all others.
//!
//! `MediaPlayer.framework` is loaded with the first thing that plays, so it costs nothing before.
//! All of this has to be called on the main thread; elsewhere it does nothing.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

/// What the user wants of what plays.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StageKey {
    /// Go on.
    Play,
    /// Stop for now.
    Pause,
    /// The one key for both.
    Toggle,
    /// The next one.
    Next,
    /// The one before.
    Previous,
    /// Go to this second.
    Seek(f64),
    /// The button in the small window: go on, or stop.
    SmallToggle,
    /// The other one: close it.
    SmallClose,
}

/// What the system is to show.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NowPlaying<'a> {
    /// Its name.
    pub title: &'a str,
    /// Who made it, or nothing.
    pub artist: &'a str,
    /// What it is on, or nothing.
    pub album: &'a str,
    /// It plays now.
    pub plays: bool,
    /// Where it is, in seconds.
    pub at: f64,
    /// How long it is; 0 if nobody knows.
    pub long: f64,
    /// There is a next one.
    pub next: bool,
    /// There is one before.
    pub previous: bool,
}

/// Nobody presses more before the window looks.
const MOST: usize = 32;
static PRESSED: Mutex<VecDeque<StageKey>> = Mutex::new(VecDeque::new());

#[cfg(target_os = "macos")]
fn press(key: StageKey) {
    {
        let mut pressed = PRESSED.lock().unwrap_or_else(PoisonError::into_inner);
        if pressed.len() >= MOST {
            return;
        }
        pressed.push_back(key);
    }
    crate::mac_app::wake();
}

/// What has been pressed since the last call. The one who called [`watch_app`](crate::watch_app) is
/// woken for it.
pub fn take_stage_keys() -> Vec<StageKey> {
    PRESSED.lock().unwrap_or_else(PoisonError::into_inner).drain(..).collect()
}

/// Shows what plays, or nothing any more.
pub fn show_playing(playing: Option<NowPlaying<'_>>) {
    #[cfg(target_os = "macos")]
    mac::show_playing(playing);
    #[cfg(not(target_os = "macos"))]
    let _ = playing;
}

/// Shows a picture of a film in the small window, which opens with the first. The pixels are
/// opaque RGBA, in rows from the top. `site` is whose film it is: that stands above the picture,
/// where no film gets to. False if there is no window.
pub fn show_small(width: u32, height: u32, pixels: &[u8], site: &str) -> bool {
    #[cfg(target_os = "macos")]
    return mac::show_small(width, height, pixels, site);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (width, height, pixels, site);
        false
    }
}

/// Which of its pictures the button has.
pub fn small_plays(plays: bool) {
    #[cfg(target_os = "macos")]
    mac::small_plays(plays);
    #[cfg(not(target_os = "macos"))]
    let _ = plays;
}

/// Closes the small window.
pub fn close_small() {
    #[cfg(target_os = "macos")]
    mac::close_small();
}

/// The row above the film, with the site and the button that closes the window.
#[cfg(target_os = "macos")]
const BAR: f64 = 28.0;

/// Where the row and the film are in a window of this size: left, bottom, width and height.
#[cfg(target_os = "macos")]
fn places(wide: f64, high: f64) -> [[f64; 4]; 2] {
    let film = (high - BAR).max(0.0);
    [[0.0, film, wide, BAR], [0.0, 0.0, wide, film]]
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn no_film_gets_to_the_name_of_its_site() {
        for (wide, high) in [(400.0, 253.0), (160.0, 88.0), (400.0, 728.0)] {
            let [bar, film] = places(wide, high);
            assert_eq!((bar[2], bar[3], film[2]), (wide, BAR, wide));
            assert!(film[1] + film[3] <= bar[1] && bar[1] + bar[3] <= high && film[3] > 0.0);
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::cell::RefCell;
    use std::ffi::CStr;
    use std::ptr::NonNull;

    use block2::RcBlock;
    use objc2::rc::{autoreleasepool, Allocated, Retained};
    use objc2::runtime::{AnyClass, AnyObject, ClassBuilder, Sel};
    use objc2::{msg_send, sel, MainThreadMarker};
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};

    use super::{places, press, NowPlaying, StageKey, BAR};
    use crate::mac_app::string;

    type Object = Retained<AnyObject>;

    /// The keys of the dictionary: title, artist, album, length, position and speed.
    const NAMES: [&CStr; 6] = [
        c"MPMediaItemPropertyTitle",
        c"MPMediaItemPropertyArtist",
        c"MPMediaItemPropertyAlbumTitle",
        c"MPMediaItemPropertyPlaybackDuration",
        c"MPNowPlayingInfoPropertyElapsedPlaybackTime",
        c"MPNowPlayingInfoPropertyPlaybackRate",
    ];
    /// `MPNowPlayingPlaybackState`
    const PLAYING: usize = 1;
    const PAUSED: usize = 2;
    const STOPPED: usize = 3;

    /// What the framework has.
    struct Center {
        info: Object,
        names: [Object; 6],
        /// For play, pause, both, a position, the next and the one before.
        commands: [Object; 6],
    }

    /// The small window.
    struct Small {
        panel: Object,
        /// Shows the film, below the row with the site.
        layer: Object,
        /// The name of the site.
        label: Object,
        button: Object,
        /// What the buttons call. They do not keep it.
        _target: Object,
        site: String,
        plays: bool,
    }

    thread_local! {
        /// `Some(None)`: it cannot be had.
        static CENTER: RefCell<Option<Option<Center>>> = const { RefCell::new(None) };
        static SMALL: RefCell<Option<Small>> = const { RefCell::new(None) };
    }

    fn class(name: &CStr) -> Option<&'static AnyClass> {
        AnyClass::get(name)
    }

    fn center() -> Option<Center> {
        const PATH: &CStr = c"/System/Library/Frameworks/MediaPlayer.framework/MediaPlayer";
        // SAFETY: a framework of the system, by a path that ends with a zero. It is never closed.
        let library = unsafe { libc::dlopen(PATH.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if library.is_null() {
            return None;
        }
        let name = |name: &CStr| {
            // SAFETY: the library is open; each of these is a constant `NSString *`, which lives as
            // long as the library.
            unsafe {
                let place = libc::dlsym(library, name.as_ptr()).cast::<*mut AnyObject>();
                if place.is_null() { None } else { Retained::retain(*place) }
            }
        };
        let [title, artist, album, long, at, rate] = NAMES;
        let names = [name(title)?, name(artist)?, name(album)?, name(long)?, name(at)?, name(rate)?];
        // SAFETY: both classes have these methods, which return the one object there is, and
        // the center these properties, each an `MPRemoteCommand`.
        unsafe {
            let info: Option<Object> = msg_send![class(c"MPNowPlayingInfoCenter")?, defaultCenter];
            let center: Option<Object> = msg_send![class(c"MPRemoteCommandCenter")?, sharedCommandCenter];
            let center = center?;
            let play: Object = msg_send![&*center, playCommand];
            let pause: Object = msg_send![&*center, pauseCommand];
            let both: Object = msg_send![&*center, togglePlayPauseCommand];
            let seek: Object = msg_send![&*center, changePlaybackPositionCommand];
            let next: Object = msg_send![&*center, nextTrackCommand];
            let previous: Object = msg_send![&*center, previousTrackCommand];
            for (command, key) in [
                (&play, StageKey::Play),
                (&pause, StageKey::Pause),
                (&both, StageKey::Toggle),
                (&next, StageKey::Next),
                (&previous, StageKey::Previous),
            ] {
                answer(command, move |_| Some(key));
            }
            answer(&seek, |event| {
                // This command has an `MPChangePlaybackPositionCommandEvent`.
                let at: f64 = msg_send![event, positionTime];
                at.is_finite().then_some(StageKey::Seek(at))
            });
            Some(Center { info: info?, names, commands: [play, pause, both, seek, next, previous] })
        }
    }

    /// Has a command press a key.
    ///
    /// # Safety
    ///
    /// `command` is an `MPRemoteCommand`.
    unsafe fn answer(command: &AnyObject, key: impl Fn(&AnyObject) -> Option<StageKey> + 'static) {
        /// `MPRemoteCommandHandlerStatusSuccess` and `…CommandFailed`
        const DONE: isize = 0;
        const FAILED: isize = 200;
        let block = RcBlock::new(move |event: NonNull<AnyObject>| -> isize {
            // SAFETY: the event lives during the call.
            match key(unsafe { event.as_ref() }) {
                Some(key) => {
                    press(key);
                    DONE
                }
                None => FAILED,
            }
        });
        // SAFETY: the method takes a block of this type, which it copies, and returns an object
        // that is only of use to take the block away again.
        let _: Option<Object> = unsafe { msg_send![command, addTargetWithHandler: &*block] };
    }

    pub fn show_playing(playing: Option<NowPlaying<'_>>) {
        if MainThreadMarker::new().is_none() {
            return;
        }
        CENTER.with_borrow_mut(|c| {
            if c.is_none() && playing.is_none() {
                return;
            }
            let Some(c) = c.get_or_insert_with(|| autoreleasepool(|_| center())) else { return };
            // SAFETY: the types are those of the properties; the dictionary gets objects that it
            // retains; this is the main thread.
            autoreleasepool(|_| unsafe {
                let on = match playing {
                    Some(p) => [true, true, true, p.long > 0.0, p.next, p.previous],
                    None => [false; 6],
                };
                for (command, on) in c.commands.iter().zip(on) {
                    let _: () = msg_send![&**command, setEnabled: on];
                }
                let state = playing.map_or(STOPPED, |p| if p.plays { PLAYING } else { PAUSED });
                let info: Option<Object> = playing.and_then(|p| dictionary(&c.names, &p));
                let _: () = msg_send![&*c.info, setNowPlayingInfo: info.as_deref()];
                let _: () = msg_send![&*c.info, setPlaybackState: state];
            });
        });
    }

    fn dictionary(names: &[Object; 6], p: &NowPlaying<'_>) -> Option<Object> {
        let (dictionary, number) = (class(c"NSMutableDictionary")?, class(c"NSNumber")?);
        // SAFETY: a dictionary with strings for keys and strings and numbers in it, which it
        // retains.
        unsafe {
            let info: Object = msg_send![dictionary, dictionary];
            let texts = [p.title, p.artist, p.album].map(|t| (!t.is_empty()).then(|| string(t)));
            let count = |v: f64| -> Object { msg_send![number, numberWithDouble: v] };
            let [title, artist, album] = texts;
            let long = (p.long > 0.0).then(|| count(p.long));
            let all = [title, artist, album, long, Some(count(p.at)), Some(count(if p.plays { 1.0 } else { 0.0 }))];
            for (name, value) in names.iter().zip(all) {
                if let Some(value) = value {
                    let _: () = msg_send![&*info, setObject: &*value, forKey: &**name];
                }
            }
            Some(info)
        }
    }

    // ----- the small window -----

    extern "C-unwind" fn toggle(_: *mut AnyObject, _: Sel, _: *mut AnyObject) {
        press(StageKey::SmallToggle);
    }

    extern "C-unwind" fn close(_: *mut AnyObject, _: Sel, _: *mut AnyObject) {
        press(StageKey::SmallClose);
    }

    fn target() -> Option<Object> {
        const NAME: &CStr = c"LeaniumSmallWindow";
        let class = match class(NAME) {
            Some(class) => class,
            None => {
                let mut builder = ClassBuilder::new(NAME, class(c"NSObject")?)?;
                // SAFETY: both are actions of a button: they take the one who sends them and
                // return nothing.
                unsafe {
                    let method: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) = toggle;
                    builder.add_method(sel!(leaniumToggle:), method);
                    let method: extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) = close;
                    builder.add_method(sel!(leaniumClose:), method);
                }
                builder.register()
            }
        };
        // SAFETY: `new` of a class made from `NSObject` without anything of its own.
        unsafe { msg_send![class, new] }
    }

    /// A picture of the system for a button.
    fn symbol(name: &str, says: &str) -> Option<Object> {
        // SAFETY: the method takes two strings and returns an image or null.
        unsafe { msg_send![class(c"NSImage")?, imageWithSystemSymbolName: &*string(name), accessibilityDescription: &*string(says)] }
    }

    fn face(plays: bool) -> Option<Object> {
        if plays { symbol("pause.fill", "Pause") } else { symbol("play.fill", "Play") }
    }

    fn rect([x, y, wide, high]: [f64; 4]) -> CGRect {
        CGRect::new(CGPoint::new(x, y), CGSize::new(wide, high))
    }

    fn open(width: u32, height: u32, site: &str) -> Option<Small> {
        const WIDE: f64 = 400.0;
        const EDGE: f64 = 20.0;
        const BUTTON: f64 = 32.0;
        /// `NSWindowStyleMaskResizable | NSWindowStyleMaskNonactivatingPanel`: without a title, and a
        /// click on it does not bring the program to the front.
        const STYLE: usize = 1 << 3 | 1 << 7;
        /// `NSBackingStoreBuffered`
        const BUFFERED: usize = 2;
        /// `NSFloatingWindowLevel`
        const FLOATING: isize = 3;
        /// `NSWindowCollectionBehaviorCanJoinAllSpaces | …FullScreenAuxiliary`
        const EVERYWHERE: usize = 1 | 1 << 8;
        /// What gives way: the edges below and right for one at the top left; all but the one below
        /// for one in the middle at the bottom; the width and what is below for a row at the
        /// top; width and height for the film.
        const TOP_LEFT: usize = 4 | 8;
        const BOTTOM: usize = 1 | 4 | 32;
        const TOP: usize = 2 | 8;
        const ALL: usize = 2 | 16;
        /// `NSLineBreakByTruncatingHead`: the end of a name says whose it is.
        const END: usize = 3;
        /// The label is lower than the row, in the middle of it, right of the button.
        const LINE: f64 = 16.0;
        const LEFT: f64 = 36.0;
        let target = target()?;
        let black_white = class(c"NSColor")?;
        // SAFETY: this is the main thread, and the types are those of AppKit. The window is not
        // released when it is closed, as it is retained here.
        unsafe {
            let screen: Option<Object> = msg_send![class(c"NSScreen")?, mainScreen];
            let free: CGRect = msg_send![&*screen?, visibleFrame];
            let high = (WIDE * f64::from(height) / f64::from(width)).clamp(60.0, 700.0) + BAR;
            let [bar, film] = places(WIDE, high);
            let place = CGRect::new(
                CGPoint::new(free.origin.x + free.size.width - WIDE - EDGE, free.origin.y + EDGE),
                CGSize::new(WIDE, high),
            );
            let empty: Allocated<AnyObject> = msg_send![class(c"NSPanel")?, alloc];
            let panel: Option<Object> = msg_send![empty, initWithContentRect: place, styleMask: STYLE, backing: BUFFERED, defer: false];
            let panel = panel?;
            let _: () = msg_send![&*panel, setReleasedWhenClosed: false];
            let _: () = msg_send![&*panel, setLevel: FLOATING];
            let _: () = msg_send![&*panel, setCollectionBehavior: EVERYWHERE];
            let _: () = msg_send![&*panel, setHidesOnDeactivate: false];
            let _: () = msg_send![&*panel, setBecomesKeyOnlyIfNeeded: true];
            let _: () = msg_send![&*panel, setMovableByWindowBackground: true];
            let _: () = msg_send![&*panel, setMinSize: CGSize::new(160.0, 60.0 + BAR)];
            let _: () = msg_send![&*panel, setTitle: &*string("Leanium")];
            let black: Object = msg_send![black_white, blackColor];
            let _: () = msg_send![&*panel, setBackgroundColor: &*black];
            let view: Option<Object> = msg_send![&*panel, contentView];
            let view = view?;
            let _: () = msg_send![&*view, setWantsLayer: true];
            // The film has a view of its own, so that nothing of it is above that.
            let empty: Allocated<AnyObject> = msg_send![class(c"NSView")?, alloc];
            let screen: Object = msg_send![empty, initWithFrame: rect(film)];
            let _: () = msg_send![&*screen, setAutoresizingMask: ALL];
            let _: () = msg_send![&*screen, setWantsLayer: true];
            let _: () = msg_send![&*view, addSubview: &*screen];
            let layer: Option<Object> = msg_send![&*screen, layer];
            let layer = layer?;
            let _: () = msg_send![&*layer, setContentsGravity: &*string("resizeAspect")];
            let _: () = msg_send![&*layer, setMasksToBounds: true];
            let white: Object = msg_send![black_white, whiteColor];
            let button = |picture: Object, action: Sel, x: f64, y: f64, edges: usize| -> Object {
                let button: Object = msg_send![class(c"NSButton").unwrap_or(black_white), buttonWithImage: &*picture, target: &*target, action: action];
                let _: () = msg_send![&*button, setFrame: CGRect::new(CGPoint::new(x, y), CGSize::new(BUTTON, BUTTON))];
                let _: () = msg_send![&*button, setAutoresizingMask: edges];
                let _: () = msg_send![&*button, setBordered: false];
                let _: () = msg_send![&*button, setContentTintColor: &*white];
                let _: () = msg_send![&*view, addSubview: &*button];
                button
            };
            // The class is there, as the panel is.
            class(c"NSButton")?;
            let _ = button(symbol("xmark.circle.fill", "Close")?, sel!(leaniumClose:), 2.0, high - (BAR + BUTTON) / 2.0, TOP_LEFT);
            let label: Object = msg_send![class(c"NSTextField")?, labelWithString: &*string(site)];
            let line = [LEFT, bar[1] + (BAR - LINE) / 2.0, WIDE - LEFT - 8.0, LINE];
            let _: () = msg_send![&*label, setFrame: rect(line)];
            let _: () = msg_send![&*label, setAutoresizingMask: TOP];
            let _: () = msg_send![&*label, setLineBreakMode: END];
            let _: () = msg_send![&*label, setTextColor: &*white];
            let font: Object = msg_send![class(c"NSFont")?, systemFontOfSize: 12.0f64];
            let _: () = msg_send![&*label, setFont: &*font];
            let _: () = msg_send![&*view, addSubview: &*label];
            let button = button(face(true)?, sel!(leaniumToggle:), (WIDE - BUTTON) / 2.0, 6.0, BOTTOM);
            let _: () = msg_send![&*panel, orderFrontRegardless];
            Some(Small { panel, layer, label, button, _target: target, site: site.to_owned(), plays: true })
        }
    }

    /// The pixels as an `NSImage`.
    fn image(width: u32, height: u32, pixels: &[u8]) -> Option<Object> {
        let (wide, high) = (width as isize, height as isize);
        if wide == 0 || high == 0 || pixels.len() != width as usize * height as usize * 4 {
            return None;
        }
        // SAFETY: without planes the object makes room itself: `bytesPerRow * high` bytes at
        // `bitmapData`, which are as many as there are pixels here, see above. The color space is a
        // string that AppKit knows.
        unsafe {
            let empty: Allocated<AnyObject> = msg_send![class(c"NSBitmapImageRep")?, alloc];
            let bits: Option<Object> = msg_send![
                empty,
                initWithBitmapDataPlanes: std::ptr::null_mut::<*mut u8>(),
                pixelsWide: wide,
                pixelsHigh: high,
                bitsPerSample: 8isize,
                samplesPerPixel: 4isize,
                hasAlpha: true,
                isPlanar: false,
                colorSpaceName: &*string("NSDeviceRGBColorSpace"),
                bytesPerRow: wide * 4,
                bitsPerPixel: 32isize
            ];
            let bits = bits?;
            let room: *mut u8 = msg_send![&*bits, bitmapData];
            if room.is_null() {
                return None;
            }
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), room, pixels.len());
            let empty: Allocated<AnyObject> = msg_send![class(c"NSImage")?, alloc];
            let image: Object = msg_send![empty, initWithSize: CGSize::new(f64::from(width), f64::from(height))];
            let _: () = msg_send![&*image, addRepresentation: &*bits];
            Some(image)
        }
    }

    pub fn show_small(width: u32, height: u32, pixels: &[u8], site: &str) -> bool {
        if MainThreadMarker::new().is_none() {
            return false;
        }
        autoreleasepool(|_| {
            let Some(image) = image(width, height, pixels) else { return false };
            SMALL.with_borrow_mut(|small| {
                if small.is_none() {
                    *small = open(width, height, site);
                }
                let Some(s) = small else { return false };
                // SAFETY: a layer shows an `NSImage` and retains it; a label takes a string.
                unsafe {
                    if s.site != site {
                        site.clone_into(&mut s.site);
                        let _: () = msg_send![&*s.label, setStringValue: &*string(site)];
                    }
                    let _: () = msg_send![&*s.layer, setContents: &*image];
                }
                true
            })
        })
    }

    pub fn small_plays(plays: bool) {
        SMALL.with_borrow_mut(|small| {
            let Some(s) = small.as_mut().filter(|s| s.plays != plays) else { return };
            s.plays = plays;
            // SAFETY: a button takes an image. It was made on this thread, the main one.
            autoreleasepool(|_| unsafe {
                if let Some(face) = face(plays) {
                    let _: () = msg_send![&*s.button, setImage: &*face];
                }
            });
        });
    }

    pub fn close_small() {
        // It is out of its place before AppKit does anything.
        if let Some(s) = SMALL.take() {
            // SAFETY: the window was made on this thread, the main one, and is retained.
            autoreleasepool(|_| unsafe {
                let _: () = msg_send![&*s.panel, close];
            });
        }
    }
}
