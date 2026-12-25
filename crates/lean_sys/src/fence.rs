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
}

/// Fences in the process of a page: it may read the fonts and libraries of the
/// system, talk to the font service and make machine code. No other file, no
/// network, no other program.
///
/// `Ok` only if the fence is up, which is tried by doing what it forbids. After
/// an error the process must end.
#[cfg(target_os = "macos")]
pub fn confine_page() -> io::Result<()> {
    // As the probe has it, without the fonts of the user: a helper has no HOME.
    confine(
        c"(version 1)
(deny default)
(allow process-info* (target self))
(allow signal (target self))
(allow sysctl-read)
(allow file-read*
  (literal \"/\") (literal \"/dev/null\") (literal \"/dev/random\") (literal \"/dev/urandom\")
  (subpath \"/System/Library\") (subpath \"/usr/lib\") (subpath \"/usr/share\")
  (subpath \"/private/var/db/timezone\")
  (subpath \"/Library/Fonts\"))
(allow file-map-executable (subpath \"/System/Library\") (subpath \"/usr/lib\"))
(allow mach-lookup (global-name \"com.apple.fonts\") (global-name \"com.apple.FontObjectsServer\"))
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
    };
    confine(&std::ffi::CString::new(profile)?)
}

#[cfg(target_os = "macos")]
fn confine(profile: &std::ffi::CStr) -> io::Result<()> {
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
    if std::fs::File::open("/private/etc/hosts").is_ok() || std::net::UdpSocket::bind("127.0.0.1:0").is_ok() {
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
