//! The microphones of the system, through its unit for voices, which takes the echo of what it plays
//! itself and noise out of the sound. The framework is opened when it is first asked for.

use std::cell::UnsafeCell;
use std::ffi::{c_void, CStr};
use std::ptr::{null, null_mut, NonNull};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use objc2_core_foundation::{CFRetained, CFString};

use super::line::{mix, PLAYS};
use super::{Caught, Device, Fault, Kind, Tell, Wish, RATE};

type Status = i32;
type Handle = *mut c_void;

/// Frames that the unit gives or takes in one piece, at most.
const MOST: u32 = 4096;

/// `AudioComponentDescription`
#[allow(dead_code)] // Read by the system.
#[repr(C)]
struct Description {
    kind: u32,
    subtype: u32,
    maker: u32,
    flags: u32,
    mask: u32,
}

/// `AudioStreamBasicDescription`
#[allow(dead_code)] // Read by the system.
#[repr(C)]
struct Format {
    rate: f64,
    id: u32,
    flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels: u32,
    bits: u32,
    reserved: u32,
}

/// `AudioBuffer`
#[repr(C)]
struct Buffer {
    channels: u32,
    size: u32,
    data: *mut c_void,
}

/// An `AudioBufferList` with one buffer.
#[repr(C)]
struct BufferList {
    count: u32,
    buffers: [Buffer; 1],
}

type Proc = unsafe extern "C" fn(*mut c_void, *mut u32, *const c_void, u32, u32, *mut BufferList) -> Status;

/// `AURenderCallbackStruct`
#[allow(dead_code)] // Read by the system.
#[repr(C)]
struct Callback {
    call: Proc,
    data: *mut c_void,
}

/// `AudioObjectPropertyAddress`
#[allow(dead_code)] // Read by the system.
#[repr(C)]
struct Address {
    what: u32,
    scope: u32,
    element: u32,
}

/// `AUVoiceIOOtherAudioDuckingConfiguration`
#[allow(dead_code)] // Read by the system.
#[repr(C)]
struct Ducking {
    advanced: u8,
    level: u32,
}

struct Api {
    find: unsafe extern "C" fn(Handle, *const Description) -> Handle,
    new: unsafe extern "C" fn(Handle, *mut Handle) -> Status,
    dispose: unsafe extern "C" fn(Handle) -> Status,
    set: unsafe extern "C" fn(Handle, u32, u32, u32, *const c_void, u32) -> Status,
    initialize: unsafe extern "C" fn(Handle) -> Status,
    uninitialize: unsafe extern "C" fn(Handle) -> Status,
    start: unsafe extern "C" fn(Handle) -> Status,
    stop: unsafe extern "C" fn(Handle) -> Status,
    render: unsafe extern "C" fn(Handle, *mut u32, *const c_void, u32, u32, *mut BufferList) -> Status,
    size: unsafe extern "C" fn(u32, *const Address, u32, *const c_void, *mut u32) -> Status,
    get: unsafe extern "C" fn(u32, *const Address, u32, *const c_void, *mut u32, *mut c_void) -> Status,
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(load).as_ref()
}

fn load() -> Option<Api> {
    let open = |path: &CStr| {
        // SAFETY: the path is a C string; the framework is one of the system and is never closed.
        let library = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        (!library.is_null()).then_some(library)
    };
    let unit = open(c"/System/Library/Frameworks/AudioToolbox.framework/AudioToolbox")?;
    let audio = open(c"/System/Library/Frameworks/CoreAudio.framework/CoreAudio")?;
    macro_rules! function {
        ($library:expr, $name:literal) => {{
            // SAFETY: the library is open, and the name a C string.
            let found = unsafe { libc::dlsym($library, $name.as_ptr()) };
            if found.is_null() {
                return None;
            }
            // SAFETY: the field it goes to has the signature that the headers of the system give
            // the function of this name.
            unsafe { std::mem::transmute::<*mut c_void, _>(found) }
        }};
    }
    Some(Api {
        find: function!(unit, c"AudioComponentFindNext"),
        new: function!(unit, c"AudioComponentInstanceNew"),
        dispose: function!(unit, c"AudioComponentInstanceDispose"),
        set: function!(unit, c"AudioUnitSetProperty"),
        initialize: function!(unit, c"AudioUnitInitialize"),
        uninitialize: function!(unit, c"AudioUnitUninitialize"),
        start: function!(unit, c"AudioOutputUnitStart"),
        stop: function!(unit, c"AudioOutputUnitStop"),
        render: function!(unit, c"AudioUnitRender"),
        size: function!(audio, c"AudioObjectGetPropertyDataSize"),
        get: function!(audio, c"AudioObjectGetPropertyData"),
    })
}

const fn code(name: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*name)
}

// ----- devices -----

/// `kAudioObjectSystemObject`, and the scopes of a property.
const SYSTEM: u32 = 1;
const GLOBAL: u32 = code(b"glob");
const INPUT: u32 = code(b"inpt");

/// How many bytes a property has.
fn size(api: &Api, object: u32, what: &[u8; 4], scope: u32) -> u32 {
    let address = Address { what: code(what), scope, element: 0 };
    let mut size = 0;
    // SAFETY: the address and the place for the size live during the call.
    let status = unsafe { (api.size)(object, &address, 0, null(), &mut size) };
    if status == 0 { size } else { 0 }
}

/// A property that is a list of numbers.
fn numbers(api: &Api, object: u32, what: &[u8; 4]) -> Vec<u32> {
    let mut list = vec![0u32; (size(api, object, what, GLOBAL) as usize / 4).min(256)];
    let mut size = (list.len() * 4) as u32;
    let address = Address { what: code(what), scope: GLOBAL, element: 0 };
    // SAFETY: there is room for `size` bytes, which are numbers whatever they are.
    let status = unsafe { (api.get)(object, &address, 0, null(), &mut size, list.as_mut_ptr().cast()) };
    list.truncate(if status == 0 { size as usize / 4 } else { 0 });
    list
}

/// A property that is a string.
fn string(api: &Api, object: u32, what: &[u8; 4]) -> Option<String> {
    let address = Address { what: code(what), scope: GLOBAL, element: 0 };
    let mut found: *mut CFString = null_mut();
    let mut size = size_of::<*mut CFString>() as u32;
    // SAFETY: there is room for one reference, which is ours then.
    let status = unsafe { (api.get)(object, &address, 0, null(), &mut size, (&raw mut found).cast()) };
    // SAFETY: as above.
    let found = unsafe { CFRetained::from_raw(NonNull::new(found).filter(|_| status == 0)?) };
    Some(found.to_string())
}

/// The numbers of the devices that hear something, the preferred one first.
fn inputs(api: &Api) -> Vec<(u32, String)> {
    let first = numbers(api, SYSTEM, b"dIn ").first().copied();
    let mut all: Vec<(u32, String)> = numbers(api, SYSTEM, b"dev#")
        .into_iter()
        .filter(|d| size(api, *d, b"stm#", INPUT) > 0)
        .filter_map(|d| Some((d, string(api, d, b"uid ")?)))
        // Made by the unit for voices itself.
        .filter(|(_, id)| !id.starts_with("VPAUAggregate"))
        .collect();
    all.sort_by_key(|(d, _)| Some(*d) != first);
    all
}

/// The microphones, the preferred one first.
pub(super) fn devices() -> Vec<Device> {
    let Some(api) = api() else { return Vec::new() };
    let named = |(number, id)| Device { kind: Kind::Microphone, label: string(api, number, b"lnam").unwrap_or_default(), id };
    inputs(api).into_iter().map(named).collect()
}

// ----- the unit -----

/// What the threads of the system have.
struct Shared {
    api: &'static Api,
    unit: Handle,
    tell: Option<Tell>,
    /// What `PLAYS` is while this one plays the lines. With two of them each would get a part.
    turn: u64,
    /// Only for the thread that brings the sound.
    room: UnsafeCell<Vec<f32>>,
}

/// There is something of the microphone.
unsafe extern "C" fn heard(data: *mut c_void, flags: *mut u32, at: *const c_void, _: u32, frames: u32, _: *mut BufferList) -> Status {
    // SAFETY: `data` is what `start` has given, which lives until the unit has stopped.
    let shared = unsafe { &*data.cast::<Shared>() };
    // SAFETY: the system calls this on one thread, never twice at once, and nobody else looks at it.
    let room = unsafe { &mut *shared.room.get() };
    let Some(room) = room.get_mut(..frames as usize) else { return -1 };
    let size = size_of_val(room) as u32;
    let mut list = BufferList { count: 1, buffers: [Buffer { channels: 1, size, data: room.as_mut_ptr().cast() }] };
    // SAFETY: the flags and the time are those of this call; the list has room for the frames.
    let status = unsafe { (shared.api.render)(shared.unit, flags, at, 1, frames, &mut list) };
    if status == 0 {
        if let Some(tell) = &shared.tell {
            tell.tell(Caught::Sound(Arc::from(&*room)));
        }
    }
    status
}

/// The loudspeaker wants something.
unsafe extern "C" fn wanted(data: *mut c_void, _: *mut u32, _: *const c_void, _: u32, frames: u32, list: *mut BufferList) -> Status {
    // SAFETY: `data` is what the unit has given, which lives until it has stopped.
    let turn = unsafe { &*data.cast::<Shared>() }.turn;
    // SAFETY: that is what the system gives.
    unsafe {
        play(frames, list, |into| {
            if PLAYS.load(Ordering::Acquire) == turn {
                mix(into);
            }
        })
    }
}

/// The same for a unit that is only there to hear.
unsafe extern "C" fn silent(_: *mut c_void, _: *mut u32, _: *const c_void, _: u32, frames: u32, list: *mut BufferList) -> Status {
    // SAFETY: that is what the system gives.
    unsafe { play(frames, list, |_| {}) }
}

/// Has the one buffer of a list filled.
///
/// # Safety
/// The list is one that the system has given for this call.
unsafe fn play(frames: u32, list: *mut BufferList, fill: impl FnOnce(&mut [f32])) -> Status {
    // SAFETY: the list lives during the call. The format has one channel, so it has one buffer.
    let Some(list) = (unsafe { list.as_mut() }).filter(|l| l.count == 1) else { return -1 };
    let [buffer] = &mut list.buffers;
    let count = (buffer.size as usize / 4).min(frames as usize);
    if buffer.data.is_null() || !buffer.data.cast::<f32>().is_aligned() {
        return -1;
    }
    // SAFETY: the buffer has room for `size` bytes, which are ours during the call; they are set before a
    // slice is made of them.
    let into = unsafe {
        std::ptr::write_bytes(buffer.data.cast::<u8>(), 0, count * 4);
        std::slice::from_raw_parts_mut(buffer.data.cast::<f32>(), count)
    };
    fill(into);
    0
}

/// A microphone that is on, or a loudspeaker alone.
pub(super) struct Unit {
    shared: *mut Shared,
    number: u64,
}

// SAFETY: the unit may be used from any thread, one after the other; the pointer is this one's alone but for
// the callbacks, which stop before it goes.
unsafe impl Send for Unit {}

/// One channel of numbers with a point.
const FORMAT: Format = Format {
    rate: RATE as f64,
    id: code(b"lpcm"),
    // Packed, and a buffer for each channel.
    flags: 1 | 8 | 32,
    bytes_per_packet: 4,
    frames_per_packet: 1,
    bytes_per_frame: 4,
    channels: 1,
    bits: 32,
    reserved: 0,
};

impl Unit {
    /// A new one of this kind, which does nothing yet.
    fn new(kind: &[u8; 4], tell: Option<Tell>) -> Result<Unit, Fault> {
        static NUMBER: AtomicU64 = AtomicU64::new(1);
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        // A loudspeaker alone plays while no microphone does.
        let turn = if tell.is_some() { number } else { 0 };
        let api = api().ok_or(Fault::Missing)?;
        let description = Description { kind: code(b"auou"), subtype: code(kind), maker: code(b"appl"), flags: 0, mask: 0 };
        let mut unit = null_mut();
        // SAFETY: the description lives during the call; what is found stays, and the new unit is ours.
        let status = unsafe {
            let component = (api.find)(null_mut(), &description);
            if component.is_null() {
                return Err(Fault::Missing);
            }
            (api.new)(component, &mut unit)
        };
        if status != 0 || unit.is_null() {
            return Err(Fault::Busy);
        }
        let shared = Box::into_raw(Box::new(Shared { api, unit, tell, turn, room: UnsafeCell::new(vec![0.0; MOST as usize]) }));
        Ok(Unit { shared, number })
    }

    /// Has it begin.
    fn begin(&self) -> bool {
        // SAFETY: `shared` lives as long as this, and has all that the callbacks need.
        unsafe {
            let shared = &*self.shared;
            (shared.api.initialize)(shared.unit) == 0 && (shared.api.start)(shared.unit) == 0
        }
    }

    // Scopes: 0 all, 1 what goes in, 2 what comes out. Elements: 1 the microphone, 0 the loudspeaker.

    /// The loudspeaker that the user has chosen, for the lines.
    pub fn output() -> Option<Unit> {
        let own = Unit::new(b"def ", None).ok()?;
        let done = own.set(8, 1, 0, &FORMAT) && own.set(14, 0, 0, &MOST) && own.set(23, 1, 0, &Callback { call: wanted, data: own.shared.cast() });
        (done && own.begin()).then_some(own)
    }

    pub fn start(wish: &Wish, tell: Tell) -> Result<Unit, Fault> {
        let devices = inputs(api().ok_or(Fault::Missing)?);
        let device = match &wish.device {
            Some(id) => devices.iter().find(|(_, i)| i == id),
            None => devices.first(),
        };
        let device = device.ok_or(Fault::Missing)?.0;
        let own = Unit::new(b"vpio", Some(tell))?;
        let done = own.set(2003, 1, 1, &1u32)
            && own.set(2000, 0, 1, &device)
            && own.set(8, 2, 1, &FORMAT)
            && own.set(8, 1, 0, &FORMAT)
            && own.set(14, 0, 0, &MOST)
            && own.set(2005, 0, 0, &Callback { call: heard, data: own.shared.cast() })
            && own.set(23, 1, 0, &Callback { call: if wish.clean { wanted } else { silent }, data: own.shared.cast() })
            && own.set(2100, 0, 1, &u32::from(!wish.clean));
        // Other programs stay as loud as they can; older systems do not know this.
        own.set(2108, 0, 1, &Ducking { advanced: 0, level: 10 });
        if !done || !own.begin() {
            return Err(Fault::Busy);
        }
        if wish.clean {
            PLAYS.store(own.number, Ordering::Release);
        }
        Ok(own)
    }

    /// Sets a property, which has the type that the headers of the system give it.
    fn set<T>(&self, what: u32, scope: u32, element: u32, value: &T) -> bool {
        // SAFETY: `shared` lives as long as this; the value is copied.
        unsafe {
            let shared = &*self.shared;
            (shared.api.set)(shared.unit, what, scope, element, std::ptr::from_ref(value).cast(), size_of::<T>() as u32) == 0
        }
    }
}

impl Drop for Unit {
    fn drop(&mut self) {
        let _ = PLAYS.compare_exchange(self.number, 0, Ordering::AcqRel, Ordering::Relaxed);
        // SAFETY: the unit is ours. After it is disposed of nobody calls back, so the box can go.
        unsafe {
            let (api, unit) = ((*self.shared).api, (*self.shared).unit);
            (api.stop)(unit);
            (api.uninitialize)(unit);
            (api.dispose)(unit);
            drop(Box::from_raw(self.shared));
        }
    }
}
