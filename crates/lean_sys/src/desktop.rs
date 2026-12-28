//! Optional interfaces of an interactive window. Helpers never opt in.
use std::sync::atomic::{AtomicBool, Ordering};
static ENABLED: AtomicBool = AtomicBool::new(false);

/// Enable access to desktop frameworks in the window process.
pub fn enable() {
    ENABLED.store(cfg!(target_os = "macos"), Ordering::Relaxed)
}

/// Whether the embedder opted in.
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Web standard order, four stick axes followed by seventeen buttons.
pub type Pad = [f32; 21];

/// State of one document's synthesizer.
#[derive(Default)]
pub struct Speech {
    #[cfg(target_os = "macos")]
    synth: Option<mac::Object>,
}

#[cfg(not(target_os = "macos"))]
/// No native controllers on this platform.
pub fn pads() -> Vec<Pad> {
    Vec::new()
}

#[cfg(not(target_os = "macos"))]
/// Installed voices, by identifier, name and language.
pub fn voices() -> Vec<[String; 3]> {
    Vec::new()
}

#[cfg(not(target_os = "macos"))]
impl Speech {
    /// Speech is unavailable.
    pub fn speak(&mut self, _: &str, _: &str, _: &str, _: [f32; 3]) -> bool {
        false
    }
    /// No active speech.
    pub fn control(&self, _: u32) -> bool {
        false
    }
}

#[cfg(target_os = "macos")]
pub use mac::{pads, voices};

#[cfg(target_os = "macos")]
mod mac {
    use super::{enabled, Pad, Speech};
    use crate::mac_app::{string, text_of};
    use objc2::{
        msg_send,
        rc::{autoreleasepool, Retained},
        runtime::{AnyClass, AnyObject},
    };
    use std::{ffi::CStr, sync::OnceLock};
    pub(super) type Object = Retained<AnyObject>;

    fn load(path: &CStr, once: &OnceLock<bool>) -> bool {
        // SAFETY: fixed system framework, lives for the process.
        enabled()
            && *once.get_or_init(|| unsafe {
                !libc::dlopen(path.as_ptr(), libc::RTLD_LOCAL | libc::RTLD_LAZY).is_null()
            })
    }

    /// Extended controllers in the order reported by GameController.
    pub fn pads() -> Vec<Pad> {
        static GC: OnceLock<bool> = OnceLock::new();
        if !load(
            c"/System/Library/Frameworks/GameController.framework/GameController",
            &GC,
        ) {
            return Vec::new();
        }
        // SAFETY: GCController.controllers is an immutable NSArray. All inputs
        // below belong to GCExtendedGamepad and return float values.
        autoreleasepool(|_| unsafe {
            let Some(class) = AnyClass::get(c"GCController") else {
                return Vec::new();
            };
            let list: Object = msg_send![class, controllers];
            let count: usize = msg_send![&*list, count];
            let mut out = Vec::new();
            for i in 0..count.min(4) {
                let controller: Object = msg_send![&*list,objectAtIndex:i];
                let pad: Option<Object> = msg_send![&*controller, extendedGamepad];
                let Some(pad) = pad else { continue };
                let left: Object = msg_send![&*pad, leftThumbstick];
                let right: Object = msg_send![&*pad, rightThumbstick];
                let d: Object = msg_send![&*pad, dpad];
                macro_rules! read {
                    ($obj:ident,$key:ident) => {{
                        let input: Option<Object> = msg_send![&*$obj, $key];
                        input.map_or(0.0, |v| {
                            let n: f32 = msg_send![&*v, value];
                            n.clamp(-1., 1.)
                        })
                    }};
                }
                out.push([
                    read!(left, xAxis),
                    -read!(left, yAxis),
                    read!(right, xAxis),
                    -read!(right, yAxis),
                    read!(pad, buttonA),
                    read!(pad, buttonB),
                    read!(pad, buttonX),
                    read!(pad, buttonY),
                    read!(pad, leftShoulder),
                    read!(pad, rightShoulder),
                    read!(pad, leftTrigger),
                    read!(pad, rightTrigger),
                    read!(pad, buttonOptions),
                    read!(pad, buttonMenu),
                    read!(pad, leftThumbstickButton),
                    read!(pad, rightThumbstickButton),
                    read!(d, up),
                    read!(d, down),
                    read!(d, left),
                    read!(d, right),
                    read!(pad, buttonHome),
                ]);
            }
            out
        })
    }

    fn voice_class() -> Option<&'static AnyClass> {
        static AV: OnceLock<bool> = OnceLock::new();
        load(
            c"/System/Library/Frameworks/AVFoundation.framework/AVFoundation",
            &AV,
        )
        .then(|| AnyClass::get(c"AVSpeechSynthesisVoice"))
        .flatten()
    }

    /// Installed voices by identifier, name and language.
    pub fn voices() -> Vec<[String; 3]> {
        let Some(class) = voice_class() else {
            return Vec::new();
        };
        // SAFETY: the three properties of an AVSpeechSynthesisVoice are NSStrings.
        autoreleasepool(|_| unsafe {
            let all: Object = msg_send![class, speechVoices];
            let n: usize = msg_send![&*all, count];
            (0..n.min(512))
                .filter_map(|i| {
                    let v: Object = msg_send![&*all,objectAtIndex:i];
                    let id: Object = msg_send![&*v, identifier];
                    let name: Object = msg_send![&*v, name];
                    let lang: Object = msg_send![&*v, language];
                    Some([text_of(&id)?, text_of(&name)?, text_of(&lang)?])
                })
                .collect()
        })
    }

    impl Speech {
        /// Speak one utterance at a time. Script owns the pending queue.
        pub fn speak(
            &mut self,
            text: &str,
            id: &str,
            lang: &str,
            [rate, pitch, volume]: [f32; 3],
        ) -> bool {
            let Some(voice) = voice_class() else {
                return false;
            };
            let Some(cls) = AnyClass::get(c"AVSpeechUtterance") else {
                return false;
            };
            let Some(synth) = AnyClass::get(c"AVSpeechSynthesizer") else {
                return false;
            };
            if text.len() > 65536
                || id.len() > 1024
                || lang.len() > 128
                || ![rate, pitch, volume].iter().all(|v| v.is_finite())
            {
                return false;
            }
            // SAFETY: retain the synthesizer until the document goes away.
            // AVSpeechUtterance's numeric properties are floats.
            autoreleasepool(|_| unsafe {
                let s = self.synth.get_or_insert_with(|| msg_send![synth, new]);
                let u: Object = msg_send![cls,speechUtteranceWithString:&*string(text)];
                let v: Option<Object> = if !id.is_empty() {
                    msg_send![voice,voiceWithIdentifier:&*string(id)]
                } else if !lang.is_empty() {
                    msg_send![voice,voiceWithLanguage:&*string(lang)]
                } else {
                    None
                };
                if let Some(v) = v {
                    let _: () = msg_send![&*u,setVoice:&*v];
                }
                let _: () = msg_send![&*u,setRate:(0.5*rate).clamp(0.05,1.)];
                let _: () = msg_send![&*u,setPitchMultiplier:pitch.clamp(0.5,2.)];
                let _: () = msg_send![&*u,setVolume:volume.clamp(0.,1.)];
                let _: () = msg_send![&**s,speakUtterance:&*u];
                true
            })
        }

        /// 0 queries speech, 1 stops, 2 pauses and 3 resumes.
        pub fn control(&self, op: u32) -> bool {
            let Some(s) = &self.synth else { return false };
            // SAFETY: AVSpeechBoundaryImmediate is NSInteger zero.
            unsafe {
                match op {
                    1 => msg_send![&**s,stopSpeakingAtBoundary:0isize],
                    2 => msg_send![&**s,pauseSpeakingAtBoundary:0isize],
                    3 => msg_send![&**s, continueSpeaking],
                    _ => msg_send![&**s, isSpeaking],
                }
            }
        }
    }
}
impl Drop for Speech {
    fn drop(&mut self) {
        self.control(1);
    }
}

#[test]
fn helpers_do_not_open_desktop_devices() {
    if !enabled() {
        assert!(pads().is_empty() && voices().is_empty());
        assert!(!Speech::default().control(0));
    }
}
