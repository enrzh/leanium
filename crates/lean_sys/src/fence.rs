//! The fences around the processes that work on what comes from the network.
//!
//! **Provisional.** `sandbox_init` with a profile of our own is deprecated and
//! not documented. That of a page: whether V8 and the fonts live behind it is
//! what `lean_js/examples/fence.rs` is to find out, which has not been run. Those
//! of the decoders were tried with a small C program on macOS 27.2 (arm64), see
//! [`Decodes`]. A fence only ever holds the calling process, and there is no way
//! out of it.

use std::io;

/// What a decoder process decodes, and with it what its fence lets through.
///
/// Every rule was needed: without it nothing came out. Without a fence, or with
/// all services allowed, no more worked. To be tried again on each new macOS, on
/// Intel, and with AVIF of more than 8 bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decodes {
    /// Pictures, by ImageIO. It has VideoToolbox decode AVIF, so this needs what
    /// films need.
    Pictures,
    /// H.264, by VideoToolbox: its service `com.apple.coremedia.videodecoder`,
    /// where the decoder runs in a process of the system, and IOSurface, in
    /// which the pictures come back. No other driver, so nothing of the GPU.
    Films,
    /// Sound files, and AAC packet by packet, by AudioToolbox:
    /// `com.apple.audio.AudioComponentRegistrar`, which names the codecs. An
    /// `AudioConverter` needs no more than a file (tried with AAC-LC of 2 and 6
    /// channels, HE-AAC and HE-AAC v2). No device: the sound is played elsewhere.
    Sound,
    /// PDF files, by Core Graphics. It needs no service at all: fonts that a file
    /// names but does not bring come from the folders of the system (tried with
    /// such fonts, with pictures, and with files in the wild).
    Papers,
}

/// Fences in the process of a page: it may read what the table says and make machine code. No
/// other file, no service of the system, no network, no other program.
///
/// | file                                 | for                                              |
/// |--------------------------------------|--------------------------------------------------|
/// | `/dev/urandom`                       | V8, for its random numbers                       |
/// | the folders of fonts                 | text. Those that the system fetches later are in a folder with a number |
/// | `/System/Library/Video`              | `lean_sys::video::decodes`: whether there is hardware for AV1 and VP9 |
/// | `SystemVersion.plist`                | `lean_sys::aac::decodes_vorbis`, `lean_sys::reads_avif` |
///
/// The libraries of the system come from the shared cache, for which no file is opened. The
/// font service is asked by the browser, see `lean_paint::ask_through`, and the time zone is in
/// `TZ`, see [`time_zone`](crate::time_zone). Tried on macOS 27.2 with a build whose page
/// program had only this text exchanged.
///
/// `Ok` only if the fence is up, which is tried by doing what it forbids. After
/// an error the process must end.
///
/// Of the facts of the machine (`sysctl`) it may read these, and not its name, when it
/// was started, or what else runs, by which a page could know it again:
///
/// | name                  | for                                                    |
/// |-----------------------|--------------------------------------------------------|
/// | `hw.pagesize_compat`  | `sysconf(_SC_PAGESIZE)`: Rust starts no thread without |
/// | `hw.pagesize`         | the same by its other name                             |
/// | `hw.ncpu`             | `sysconf(_SC_NPROCESSORS_ONLN)`: Rust, V8              |
/// | `hw.memsize`          | V8, for the size of its heap                           |
/// | `hw.optional.arm.`    | V8, for what the processor can do                      |
///
/// Found on macOS 27.2 (arm64) with the headless browser, not with a page process:
/// `sandbox-exec -p '(version 1)(allow default)(deny sysctl-read)(allow sysctl-read ...)'`
/// and one name less each time, with a page that has machine code, WebAssembly, dates
/// and signs of several scripts. Only the first and the third changed something there;
/// the last two are from the source of V8, which goes on without an answer, but
/// slower. The system also asks for `kern.osproductversion`, `kern.osvariant_status`
/// and `hw.ephemeral_storage`, and does without.
///
/// **If a page process ends at its start or draws something else** after an update of
/// macOS, V8 or Rust: a name that is missing is nowhere reported. Try it in the same
/// way, first with `(allow sysctl-read)` alone, then with one half of the names of
/// `sysctl -aN`, and so on. `lean_js/examples/fence.rs` has the same list.
#[cfg(target_os = "macos")]
pub fn confine_page() -> io::Result<()> {
    // As the probe has it. No fonts of the user: a helper has no HOME.
    confine(
        c"(version 1)
(deny default)
(allow signal (target self))
(allow sysctl-read
  (sysctl-name \"hw.pagesize\") (sysctl-name \"hw.pagesize_compat\") (sysctl-name \"hw.ncpu\") (sysctl-name \"hw.memsize\")
  (sysctl-name-prefix \"hw.optional.arm.\"))
(allow file-read-data file-read-metadata
  (literal \"/dev/urandom\") (literal \"/System/Library/CoreServices/SystemVersion.plist\")
  (subpath \"/System/Library/Video\")
  (subpath \"/System/Library/Fonts\") (subpath \"/Library/Fonts\")
  (literal \"/System/Library/AssetsV2\")
  (regex #\"^/System/Library/AssetsV2/com_apple_MobileAsset_Font[0-9]+(/|$)\"))
(allow dynamic-code-generation)
",
    )
}

/// Fences in a process that runs a decoder of the system: it may read the
/// libraries of the system and ask for the facts of the machine, and what
/// [`Decodes`] says. No other file, no network, no other program, no machine
/// code of its own.
///
/// Loads the frameworks first, so call it before any byte of a page is here.
/// `Ok` and errors as with [`confine_page`].
#[cfg(target_os = "macos")]
pub fn confine_decoder(what: Decodes) -> io::Result<()> {
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFBundleGetMainBundle() -> *const std::ffi::c_void;
    }

    // The frameworks ask for it, and it looks at the folder of the program. If
    // that is forbidden it is null, which ImageIO does not expect.
    // SAFETY: takes nothing; what it returns belongs to the system.
    if unsafe { CFBundleGetMainBundle() }.is_null() {
        return Err(io::Error::other("no main bundle"));
    }
    let loaded = match what {
        Decodes::Pictures => crate::reads_avif(),
        Decodes::Films => crate::video::load(),
        Decodes::Sound => crate::audio::load() && crate::aac::load(),
        // Linked, and what it loads later it finds in the folders of the system.
        Decodes::Papers => true,
    };
    if !loaded {
        return Err(io::Error::other("the system has no such decoder"));
    }
    // `hw.`: the software decoder of AV1 asks for the number of processors.
    macro_rules! decoder {
        ($more:literal) => {
            concat!(
                "(version 1)
(deny default)
(allow sysctl-read (sysctl-name-prefix \"hw.\"))
(allow file-read*
  (literal \"/\") (literal \"/dev/null\") (literal \"/dev/random\") (literal \"/dev/urandom\")
  (subpath \"/System/Library\") (subpath \"/usr/lib\"))
(allow file-map-executable (subpath \"/System/Library\") (subpath \"/usr/lib\"))
",
                $more
            )
        };
    }
    let profile = match what {
        Decodes::Pictures | Decodes::Films => decoder!(
            "(allow mach-lookup (global-name \"com.apple.coremedia.videodecoder\"))
(allow iokit-open (iokit-user-client-class \"IOSurfaceRootUserClient\"))
"
        ),
        Decodes::Sound => decoder!("(allow mach-lookup (global-name \"com.apple.audio.AudioComponentRegistrar\"))\n"),
        Decodes::Papers => decoder!(""),
    };
    confine(&std::ffi::CString::new(profile)?)
}

/// Fences in the process that draws with the graphics processor for WebGL, for all pages. It may ask for the size of
/// a page of memory and the number of processors, which Rust starts no thread without, and speak to
/// `com.apple.MTLCompilerService`, a process of the system that compiles shaders. No file, not even of the system,
/// no driver to open, no network, no other program, no machine code of its own.
///
/// The device is opened before, and with it the drivers for it, `AGXDeviceUserClient` and IOSurface; these connections
/// stay, and are the way that is left: into the driver, with what Metal writes there. Call it before any byte of a page is here.
///
/// Tried on macOS 27.2 (arm64, M6) with a small Objective-C program, not with ours: with this profile and the device opened before,
/// compiling shaders, pipelines, pictures, cubes, levels, depth, blending, 512 MB of buffers, more queues, three
/// compilers at once and drawing into shared memory all work. Without the service no shader compiles; opened behind the fence there is no device.
/// `IOSurfaceCreate` works too, also without a rule for it.
/// If shaders do not compile after an update of macOS, allow `(iokit-open)` and the files of [`confine_decoder`] first, and take
/// away one after the other.
///
/// `Ok` and errors as with [`confine_page`]; an error, too, if there is no graphics processor.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub fn confine_gpu() -> io::Result<()> {
    if !crate::metal::prepare() {
        return Err(io::Error::other("there is no graphics processor"));
    }
    put_up(
        c"(version 1)
(deny default)
(allow sysctl-read (sysctl-name \"hw.pagesize\") (sysctl-name \"hw.pagesize_compat\") (sysctl-name \"hw.ncpu\"))
(allow mach-lookup (global-name \"com.apple.MTLCompilerService\"))
",
        false,
    )
}

/// There is no way to the graphics processor here.
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
pub fn confine_gpu() -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Fences in the process that has the network of video calls. It may send to and receive from any address by
/// UDP, and nothing else: no file, not even of the system, no TCP, so no web site and no server of this machine
/// but those that speak UDP, no other program, no service of the system, so no names of hosts either.
///
/// Tried on macOS 27.2 with a small Swift program, not with ours: with this profile binding, connecting and
/// random numbers work; a TCP connection is refused, and so are the keys of Security.framework.
///
/// `Ok` and errors as with [`confine_page`].
#[cfg(target_os = "macos")]
pub fn confine_call() -> io::Result<()> {
    #[cfg(target_arch = "aarch64")]
    crate::metal::forbid();
    put_up(
        c"(version 1)
(deny default)
(allow sysctl-read (sysctl-name \"hw.pagesize\") (sysctl-name \"hw.pagesize_compat\") (sysctl-name \"hw.ncpu\"))
(allow network-bind (local udp))
(allow network-inbound (local udp))
(allow network-outbound (remote udp))
",
        true,
    )
}

/// There is no fence here yet.
#[cfg(not(target_os = "macos"))]
pub fn confine_call() -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(target_os = "macos")]
fn confine(profile: &std::ffi::CStr) -> io::Result<()> {
    // The fence has no way to the graphics processor, so nobody shall try.
    #[cfg(target_arch = "aarch64")]
    crate::metal::forbid();
    put_up(profile, false)
}

#[cfg(target_os = "macos")]
fn put_up(profile: &std::ffi::CStr, network: bool) -> io::Result<()> {
    use std::ffi::{c_char, c_int, CStr};

    extern "C" {
        fn sandbox_init(profile: *const c_char, flags: u64, error: *mut *mut c_char) -> c_int;
        fn sandbox_free_error(error: *mut c_char);
    }

    let mut error = std::ptr::null_mut();
    // SAFETY: both pointers are valid during the call, and the text ends with 0.
    // It only changes what the system lets this process do.
    if unsafe { sandbox_init(profile.as_ptr(), 0, &mut error) } != 0 {
        if error.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: after a failure it is a text that ends with 0 and is ours
        // until it is given back, once.
        let text = unsafe {
            let text = CStr::from_ptr(error).to_string_lossy().into_owned();
            sandbox_free_error(error);
            text
        };
        return Err(io::Error::other(text));
    }
    // Both work for every program that is not fenced in.
    if std::fs::File::open("/private/etc/hosts").is_ok() || !network && std::net::UdpSocket::bind("127.0.0.1:0").is_ok() {
        return Err(io::Error::other("the fence does not hold"));
    }
    Ok(())
}

/// There is no fence here yet.
#[cfg(not(target_os = "macos"))]
pub fn confine_page() -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// There is no fence here yet, and no decoder.
#[cfg(not(target_os = "macos"))]
pub fn confine_decoder(_: Decodes) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}
