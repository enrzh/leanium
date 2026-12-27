//! The graphics processor, for WebGL (`lean_paint::webgl`).
//!
//! Only the process for it uses it, which is [fenced in](crate::confine_gpu) and has nothing else. Nothing of it is
//! there before [`Gpu::open`]: the framework is opened by its path, not linked,
//! so programs that never draw with it do not load it. A process that is [fenced
//! in](crate::confine_page) for something else gets none.
//!
//! The functions check every range themselves, so that no arguments make them read or write
//! outside of a buffer or a picture. What they cannot check is the program, so they take only a
//! [`Linked`], which nothing but the translator in [`shader`](crate::shader) can make.
//!
//! Work and memory have limits, and all counts: each pass, copy and draw, and memory until the graphics
//! processor is done with it, not only until it is dropped here. When enough has gathered it is handed
//! over, and only a few of those works are under way. How long one takes is not known before; a page whose work
//! fails or takes too long finds its [`Trouble`] noted, and gets no other [`Gpu`]; those that it has are lost.
//! Time in which others had work under way, or were in the way of a compiler, is not held against anyone.
//!
//! All pictures begin with zeros. Buffers are only written by the processor and only read by the
//! graphics processor; one that is still being read is replaced by a copy when it is written.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::ffi::{c_void, CStr};
use std::os::fd::OwnedFd;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use block2::{Block, RcBlock};
use objc2::encode::{Encode, Encoding};
use objc2::msg_send;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyClass, AnyObject};

use crate::mac_app::{string, text_of};
use crate::shader::{self, Form, Linked};
use crate::sheet::{imp::Map, MAX_SHEET, SHEET_PAGE};
use crate::Trouble;

type Object = Retained<AnyObject>;

/// Bytes that one [`Gpu`] and all of the process may hold.
const MOST: usize = 512 << 20;
const MOST_ALL: usize = 1 << 30;
/// Work that has been handed over and is not done.
const UNDER_WAY: u64 = 3;
/// How long to wait for work. The system ends what takes too long after some seconds itself.
const PATIENCE: Duration = Duration::from_secs(5);
/// Bytes made, and steps, after which work is handed over: what is dropped lives until then. A draw is one
/// step; what needs an encoder of its own is more.
const FRESH: usize = 128 << 20;
const STEPS: usize = 4096;
const ENCODER: usize = 8;
/// Every buffer and picture counts for so many bytes at least.
const LEAST: usize = 4096;
/// Words of shaders (see [`Linked::work`]) and pixels after which work is handed over, those that one draw
/// may have, and those that vertices may have in a second. For fragments they are a guess: each pixel of the area
/// once. A graphics processor does about 2^40 or 2^41 a second.
const WORK: u64 = 1 << 37;
const MOST_WORK: u64 = 1 << 40;
const MOST_VERTEX_WORK: u64 = 1 << 41;
/// Vertices or indices of one draw.
const MOST_VERTICES: u32 = 1 << 24;
/// Programs that are compiled at the same time, and how long to wait until another one can be.
const COMPILERS: usize = 2;
const QUEUE: Duration = Duration::from_millis(2500);
/// Compilers that took too long and still run. They cannot be stopped. With so many there are no other programs.
const LEFT_ALONE: usize = 4;
/// The longest side of a picture.
pub const MAX_SIDE: u32 = 8192;
/// The buffers for vertices begin here; the first one has the constants.
const FIRST_BUFFER: usize = 8;
/// Constants up to here need no buffer.
const INLINE: usize = 4096;

const RGBA8: usize = 70;
const DEPTH_STENCIL: usize = 260;

static FENCED: AtomicBool = AtomicBool::new(false);
static ALLOWED: AtomicBool = AtomicBool::new(false);
static ALL: AtomicUsize = AtomicUsize::new(0);

/// This process gets no graphics processor from now on.
pub(crate) fn forbid() {
    FENCED.store(true, Ordering::Relaxed);
}

/// Has the graphics processor ready before a fence goes up, behind which it could not be opened. False if there is none.
pub(crate) fn prepare() -> bool {
    allow();
    available() && autoreleasepool(|_| device().is_some())
}

/// Lets this process use the graphics processor, which it does not do by itself, unless it is fenced in.
pub fn allow() {
    ALLOWED.store(true, Ordering::Relaxed);
}

/// Whether [`Gpu::open`] has a chance: only after [`allow`]. Loads nothing.
pub fn available() -> bool {
    ALLOWED.load(Ordering::Relaxed) && !FENCED.load(Ordering::Relaxed)
}

macro_rules! plain {
    ($name:ident { $($field:ident: $kind:ty),* }) => {
        #[repr(C)]
        #[derive(Clone, Copy)]
        // Only the system reads them.
        #[allow(dead_code)]
        struct $name { $($field: $kind),* }
        // SAFETY: laid out as the system has it; its name is not in the encoding.
        unsafe impl Encode for $name {
            const ENCODING: Encoding = Encoding::Struct("?", &[$(<$kind>::ENCODING),*]);
        }
    };
}
// `MTLOrigin` and `MTLSize`, `MTLClearColor`, `MTLViewport`, `MTLScissorRect`
plain!(Three { x: usize, y: usize, z: usize });
plain!(Color4 { r: f64, g: f64, b: f64, a: f64 });
plain!(View { x: f64, y: f64, w: f64, h: f64, near: f64, far: f64 });
plain!(Cut { x: usize, y: usize, w: usize, h: usize });

/// Bytes that count for the limits as long as this lives, and then until the work that may use them is done.
struct Held {
    bytes: usize,
    own: Arc<Progress>,
}

impl Held {
    fn new(bytes: usize, own: &Arc<Progress>) -> Option<Held> {
        let mut state = own.lock();
        state.release();
        if state.bytes.checked_add(bytes)? > MOST {
            return None;
        }
        if ALL.fetch_add(bytes, Ordering::Relaxed).saturating_add(bytes) > MOST_ALL {
            ALL.fetch_sub(bytes, Ordering::Relaxed);
            return None;
        }
        state.bytes += bytes;
        drop(state);
        Some(Held { bytes, own: own.clone() })
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut state = self.own.lock();
        let now = state.now;
        state.resting.push_back((now, self.bytes));
        state.release();
    }
}

/// How far the work is, and the memory that it holds.
#[derive(Default)]
struct Progress {
    state: Mutex<State>,
    changed: Condvar,
    /// Who hears of it if work fails. The last one says who it is for: those with the same one are the same site.
    troubles: Vec<Trouble>,
}

/// Works of all sites that are under way.
#[derive(Default)]
struct Crowd {
    /// Each site with the number of its works.
    list: Vec<(Trouble, usize)>,
    /// The last time that there were works of more than one site.
    mixed: Option<Instant>,
}

static CROWD: Mutex<Crowd> = Mutex::new(Crowd { list: Vec::new(), mixed: None });

impl Crowd {
    fn look(&mut self) {
        if self.list.len() > 1 {
            self.mixed = Some(Instant::now());
        }
    }

    fn begin(&mut self, site: &Trouble) {
        match self.list.iter_mut().find(|s| s.0.is_same(site)) {
            Some(s) => s.1 += 1,
            None => self.list.push((site.clone(), 1)),
        }
        self.look();
    }

    fn end(&mut self, site: &Trouble) {
        self.look();
        if let Some(i) = self.list.iter().position(|s| s.0.is_same(site)) {
            self.list[i].1 -= 1;
            if self.list[i].1 == 0 {
                self.list.swap_remove(i);
            }
        }
    }

    /// Since when a site has had the graphics processor for itself, if it has, but not before `begun`.
    fn alone(&self, site: &Trouble, begun: Instant) -> Option<Instant> {
        let is_alone = self.list.iter().all(|s| s.0.is_same(site));
        is_alone.then(|| self.mixed.map_or(begun, |m| m.max(begun)))
    }
}

fn crowd() -> MutexGuard<'static, Crowd> {
    CROWD.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct State {
    /// The last work that is done.
    done: u64,
    /// The one that is written now, or else the last one.
    now: u64,
    failed: bool,
    /// Bytes that count, with those in `resting`.
    bytes: usize,
    /// Bytes that were dropped, each with the last work that may use them. The numbers only rise.
    resting: VecDeque<(u64, usize)>,
}

impl State {
    /// Gives up what no work uses any more.
    fn release(&mut self) {
        while let Some((number, bytes)) = self.resting.front().copied() {
            if number > self.done {
                return;
            }
            self.resting.pop_front();
            self.bytes = self.bytes.saturating_sub(bytes);
            ALL.fetch_sub(bytes, Ordering::Relaxed);
        }
    }
}

impl State {
    /// Work after `sent` will never run.
    fn drop_unsent(&mut self, sent: u64) {
        self.now = sent;
        self.resting.iter_mut().for_each(|r| r.0 = r.0.min(sent));
        self.release();
    }
}

impl Progress {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn done(&self) -> u64 {
        self.lock().done
    }

    fn trouble(&self) {
        self.troubles.iter().for_each(Trouble::note);
    }

    /// Whether work failed here or elsewhere on the same page or site.
    fn is_troubled(&self) -> bool {
        self.troubles.iter().any(Trouble::is_noted)
    }

    fn site(&self) -> Trouble {
        self.troubles.last().cloned().unwrap_or_default()
    }

    /// Work ended. Called on a thread of the system. If it was not `well`, it may still be the `fault` of others,
    /// and if it was, it may have been too long.
    fn ended(&self, number: u64, well: bool, fault: bool) {
        if fault {
            self.trouble();
        }
        let mut state = self.lock();
        state.done = state.done.max(number);
        state.failed |= !well;
        state.release();
        self.changed.notify_all();
    }

    /// Waits until the work with this number is done. False if that takes too long or some work failed.
    fn wait(&self, number: u64) -> bool {
        let (begun, site) = (Instant::now(), self.site());
        let mut left = PATIENCE;
        loop {
            let (state, late) =
                self.changed.wait_timeout_while(self.lock(), left, |s| s.done < number && !s.failed).unwrap_or_else(PoisonError::into_inner);
            let failed = state.failed;
            drop(state);
            if !late.timed_out() {
                return !failed;
            }
            // It is only its own fault if nobody else was there all the time. Else the system finds who it was.
            let alone = crowd().alone(&site, begun).map(|since| since.elapsed());
            if alone.is_some_and(|time| time >= PATIENCE) {
                self.trouble();
                return false;
            }
            let rest = (PATIENCE * 2).saturating_sub(begun.elapsed());
            if rest.is_zero() {
                return false;
            }
            left = alone.map_or(PATIENCE / 10, |time| PATIENCE.saturating_sub(time)).max(Duration::from_millis(1)).min(rest);
        }
    }
}

/// Numbers for vertices or indices.
pub struct Buffer {
    object: Object,
    len: usize,
    /// The last work that reads it.
    used: Cell<u64>,
    /// The highest index in a part of it: offset, count, whether they have 32 bits.
    highest: RefCell<HashMap<(usize, usize, bool), u32>>,
    held: Held,
}

impl Buffer {
    /// Its bytes.
    pub fn bytes(&self) -> &[u8] {
        if self.len == 0 {
            return &[];
        }
        // SAFETY: shared memory of at least `len` bytes that were all set when it was made. It is
        // only written by `Gpu::write`, which wants it for itself alone.
        unsafe {
            let at: *mut c_void = msg_send![&*self.object, contents];
            if at.is_null() {
                return &[];
            }
            std::slice::from_raw_parts(at.cast::<u8>(), self.len)
        }
    }

    /// The highest of `count` indices from byte `offset` on, or `None` if they are not all in it.
    /// They have 32 bits if `wide`, or else 16.
    pub fn highest(&self, offset: usize, count: usize, wide: bool) -> Option<u32> {
        let key = (offset, count, wide);
        if let Some(known) = self.highest.borrow().get(&key) {
            return Some(*known);
        }
        let size = if wide { 4 } else { 2 };
        let part = self.bytes().get(offset..offset.checked_add(count.checked_mul(size)?)?)?;
        let most = if wide {
            part.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).max()
        } else {
            part.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).max().map(u32::from)
        }?;
        let mut known = self.highest.borrow_mut();
        if known.len() >= 1024 {
            known.clear();
        }
        known.insert(key, most);
        Some(most)
    }
}

/// What a [`Texture`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Red, green, blue and alpha with 8 bits each.
    Flat,
    /// Six of them.
    Cube,
    /// Depth with 32 bits, and 8 bits of stencil. It cannot be read by programs.
    Depth,
}

/// A picture that the graphics processor has. Line 0 is where `t` is 0.
pub struct Texture {
    object: Object,
    kind: Kind,
    width: u32,
    height: u32,
    levels: u32,
    _held: Held,
}

impl Texture {
    /// Width and height of the largest level.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    /// How many levels there are.
    pub fn levels(&self) -> u32 {
        self.levels
    }

    fn level(&self, level: u32) -> Option<(u32, u32)> {
        (level < self.levels).then(|| ((self.width >> level).max(1), (self.height >> level).max(1)))
    }

    /// Whether an area of a level is in it, and not empty.
    fn has(&self, at: Spot, [x, y, w, h]: [u32; 4]) -> bool {
        let within = |v: u32, len: u32, side: u32| len > 0 && v.checked_add(len).is_some_and(|end| end <= side);
        at.face < if self.kind == Kind::Cube { 6 } else { 1 } && self.level(at.level).is_some_and(|s| within(x, w, s.0) && within(y, h, s.1))
    }
}

/// A level and a side of a cube.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Spot {
    /// 0 for the largest.
    pub level: u32,
    /// 0 for what is no cube.
    pub face: u32,
}

/// How pictures are read. The numbers are those of the system.
pub struct Sampler(Object);

/// What depth and stencil do. The numbers are those of the system.
pub struct DepthState(Object);

/// One side of the stencil test.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub struct Stencil {
    pub compare: u8,
    pub fail: u8,
    pub depth_fail: u8,
    pub pass: u8,
    pub read: u32,
    pub write: u32,
}

/// Two functions that belong together.
pub struct Program {
    vertex: Object,
    fragment: Object,
    registers: [u32; 2],
    cubes: [Vec<shader::Sampler>; 2],
    work: [u64; 2],
}

/// Where one input of a vertex function comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Fetch {
    /// Its number in the program.
    pub location: u32,
    /// How the numbers are written.
    pub format: Format,
    /// Bytes from one vertex to the next, a multiple of 4. 0 for the same value everywhere, which must be four floats.
    pub stride: u32,
}

/// Up to four numbers that become floats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Format {
    /// What each of them is.
    pub number: Number,
    /// 1 to 4.
    pub count: u8,
}

/// The integers become -1 to 1, or 0 to 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub enum Number {
    Float,
    I8,
    U8,
    I16,
    U16,
}

impl Format {
    /// Bytes for one vertex.
    pub fn bytes(self) -> u32 {
        let one = match self.number {
            Number::Float => 4,
            Number::I8 | Number::U8 => 1,
            Number::I16 | Number::U16 => 2,
        };
        one * u32::from(self.count)
    }

    /// `MTLVertexFormat`
    fn code(self) -> Option<usize> {
        let (one, two) = match self.number {
            Number::Float => (28, 29),
            Number::U8 => (47, 7),
            Number::I8 => (48, 10),
            Number::U16 => (51, 19),
            Number::I16 => (52, 22),
        };
        match self.count {
            1 => Some(one),
            2..=4 => Some(two + usize::from(self.count) - 2),
            _ => None,
        }
    }
}

/// Mixing with what is there: for color and for alpha the operation, the factor of the new and that of
/// the old. The numbers are those of the system.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub struct Blend {
    pub color: [u8; 3],
    pub alpha: [u8; 3],
}

/// What a [`Pipeline`] is made for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub struct Setup {
    pub inputs: Vec<Fetch>,
    pub blend: Option<Blend>,
    /// Red, green, blue, alpha.
    pub mask: [bool; 4],
    pub has_color: bool,
    pub has_depth: bool,
}

/// A program with the way its vertices are read and its colors are written.
pub struct Pipeline {
    object: Object,
    setup: Setup,
    registers: [u32; 2],
    cubes: [Vec<shader::Sampler>; 2],
    work: [u64; 2],
}

/// What is drawn on. Both have the same size, or the smaller one counts.
#[derive(Clone, Copy, Default)]
pub struct Target<'a> {
    /// A picture that is not [`Kind::Depth`].
    pub color: Option<(&'a Texture, Spot)>,
    /// One that is.
    pub depth: Option<&'a Texture>,
}

impl Target<'_> {
    /// Width and height, if that is something to draw on.
    fn size(&self) -> Option<(u32, u32)> {
        let color = match self.color {
            Some((t, at)) => {
                if t.kind == Kind::Depth || !t.has(at, [0, 0, 1, 1]) {
                    return None;
                }
                t.level(at.level)
            }
            None => None,
        };
        let depth = match self.depth {
            Some(t) if t.kind != Kind::Depth => return None,
            Some(t) => Some(t.size()),
            None => None,
        };
        match (color, depth) {
            (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.min(b.1))),
            (a, b) => a.or(b),
        }
    }

    fn key(&self) -> Key {
        let address = |t: &Texture| Retained::as_ptr(&t.object) as usize;
        (self.color.map(|(t, at)| (address(t), at)), self.depth.map(address))
    }
}

type Key = (Option<(usize, Spot)>, Option<usize>);

/// Where the numbers of an input are.
#[derive(Clone, Copy)]
pub enum Source<'a> {
    /// From this byte on, a multiple of 4.
    Buffer(&'a Buffer, usize),
    /// For all vertices.
    Value([f32; 4]),
}

/// What the vertices make.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Shape {
    Points = 0,
    Lines = 1,
    LineStrip = 2,
    Triangles = 3,
    TriangleStrip = 4,
}

/// Which vertices.
#[derive(Clone, Copy)]
#[allow(missing_docs)]
pub enum Vertices<'a> {
    Row { first: u32, count: u32 },
    /// Indices of 32 bits if `wide`, or else of 16, from byte `offset` on.
    Listed { buffer: &'a Buffer, offset: usize, count: u32, wide: bool },
}

/// One call to draw.
pub struct Draw<'a> {
    /// What to draw on.
    pub target: Target<'a>,
    /// How.
    pub pipeline: &'a Pipeline,
    /// Depth and stencil.
    pub depth: &'a DepthState,
    /// One for each of the inputs of the pipeline.
    pub sources: &'a [Source<'a>],
    /// For the vertex and the fragment function.
    pub constants: [&'a [f32]; 2],
    /// Likewise, one for each that the program has.
    pub textures: [&'a [(&'a Texture, &'a Sampler)]; 2],
    /// x, y, width, height, the depth of what is near and of what is far.
    pub viewport: [f64; 6],
    /// x, y, width, height. What lies outside of the target is cut off.
    pub scissor: [u32; 4],
    /// 0: both sides are drawn, 1: not the front, 2: not the back.
    pub cull: u8,
    /// Whether the front goes against the clock, as seen with line 0 at the top.
    pub front_is_left: bool,
    /// For blending.
    pub blend_color: [f32; 4],
    /// For the front and the back.
    pub stencil: [u32; 2],
    /// Added to the depth, and times the slope.
    pub bias: [f32; 2],
    /// Points, lines, triangles.
    pub shape: Shape,
    /// Which.
    pub vertices: Vertices<'a>,
}

/// Why something was not done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// It reaches out of a buffer or a picture, or does not fit together.
    Wrong,
    /// There is no memory, or it is over the limit, or it is more work than one may ask for.
    Memory,
    /// Some work failed or took too long. Nothing works any more.
    Lost,
}

enum Encoder {
    Draw(Object, Key),
    Copy(Object),
}

/// Memory that another process sees, see [`Sheet`](crate::Sheet), to draw into.
pub struct Shared {
    object: Object,
    // After what the system has of it.
    memory: Option<Map>,
    /// Work that writes to it may still be under way.
    busy: Cell<bool>,
}

impl Drop for Shared {
    fn drop(&mut self) {
        if self.busy.get() {
            // It has to stay where it is. This happens once for a context that is lost.
            std::mem::forget(self.memory.take());
        }
    }
}

/// A connection to the graphics processor. It stays on its thread.
pub struct Gpu {
    device: Object,
    queue: Object,
    /// What is written now.
    commands: Option<Object>,
    encoder: Option<Encoder>,
    progress: Arc<Progress>,
    /// The number of the last work handed over.
    sent: u64,
    /// Since the last time that work was handed over: bytes made, steps, work.
    fresh: usize,
    steps: usize,
    work: u64,
    /// Work of vertices, and the second in which it was asked for.
    vertices: (Instant, u64),
    lost: bool,
}

/// The device, for all threads.
struct Device(Object);

// SAFETY: the system says that a device may be used on any thread, also at the same time.
unsafe impl Send for Device {}
// SAFETY: as above.
unsafe impl Sync for Device {}

/// The graphics processor. It is asked for once, as a fence may be around this process later.
fn device() -> Option<Object> {
    static DEVICE: OnceLock<Option<Device>> = OnceLock::new();
    DEVICE.get_or_init(|| find_device().map(Device)).as_ref().map(|d| d.0.clone())
}

/// `MTLCreateSystemDefaultDevice`, from the framework of the system.
fn find_device() -> Option<Object> {
    const PATH: &CStr = c"/System/Library/Frameworks/Metal.framework/Metal";
    // SAFETY: the path is a C string; the framework is one of the system and is never closed, so its
    // classes and functions stay.
    let library = unsafe { libc::dlopen(PATH.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
    if library.is_null() {
        return None;
    }
    // SAFETY: a handle that is open, and a C string.
    let found = unsafe { libc::dlsym(library, c"MTLCreateSystemDefaultDevice".as_ptr()) };
    if found.is_null() {
        return None;
    }
    // SAFETY: the function of that name takes nothing and returns an object that belongs to the
    // caller, or null.
    unsafe {
        let make: unsafe extern "C" fn() -> *mut AnyObject = std::mem::transmute(found);
        Retained::from_raw(make())
    }
}

fn class(name: &CStr) -> Option<&'static AnyClass> {
    AnyClass::get(name)
}

/// A new object of a class for describing something.
fn new(name: &CStr) -> Option<Object> {
    let class = class(name)?;
    // SAFETY: the classes that are asked for have `new`, as every other.
    unsafe { msg_send![class, new] }
}

/// The first element of what `colorAttachments` and the like return.
fn at(list: &AnyObject, i: usize) -> Option<Object> {
    // SAFETY: only called with those arrays of descriptors, and with an index that they have.
    unsafe { msg_send![list, objectAtIndexedSubscript: i] }
}

impl Gpu {
    /// Opens the graphics processor. `None` if there is none for this process, or if one of the `troubles` was
    /// noted. They are if work fails here, also after this was dropped, and once one is noted, all that were opened
    /// with it are lost. The last one is that of the site.
    pub fn open(troubles: &[Trouble]) -> Option<Gpu> {
        if !available() || troubles.iter().any(Trouble::is_noted) {
            return None;
        }
        autoreleasepool(|_| {
            let device = device()?;
            // SAFETY: a method of every device, without arguments.
            let queue: Option<Object> = unsafe { msg_send![&*device, newCommandQueue] };
            Some(Gpu {
                device,
                queue: queue?,
                commands: None,
                encoder: None,
                // Without any, it is a site of its own.
                progress: Arc::new(Progress {
                    troubles: if troubles.is_empty() { vec![Trouble::default()] } else { troubles.to_vec() },
                    ..Progress::default()
                }),
                sent: 0,
                fresh: 0,
                steps: 0,
                work: 0,
                vertices: (Instant::now(), 0),
                lost: false,
            })
        })
    }

    /// Whether some work failed. Then nothing works any more.
    pub fn is_lost(&self) -> bool {
        self.lost || self.progress.is_troubled()
    }

    /// Bytes of its buffers and pictures, with those that were dropped but are still in use.
    pub fn bytes(&self) -> usize {
        self.progress.lock().bytes
    }

    /// Whether a buffer was made here, as only then the numbers of works mean the same.
    fn owns(&self, buffer: &Buffer) -> bool {
        Arc::ptr_eq(&buffer.held.own, &self.progress)
    }

    // ----- work -----

    fn commands(&mut self) -> Result<Object, Refused> {
        if self.is_lost() {
            return Err(Refused::Lost);
        }
        if let Some(commands) = &self.commands {
            return Ok(commands.clone());
        }
        // SAFETY: a method of every queue, without arguments. There are never as many under way
        // that it waits.
        let commands: Option<Object> = unsafe { msg_send![&*self.queue, commandBuffer] };
        self.commands = commands.clone();
        if commands.is_some() {
            self.progress.lock().now = self.sent + 1;
        }
        commands.ok_or(Refused::Memory)
    }

    fn end(&mut self) {
        if let Some(Encoder::Draw(encoder, _) | Encoder::Copy(encoder)) = self.encoder.take() {
            // SAFETY: an encoder that is open, which happens once.
            let () = unsafe { msg_send![&*encoder, endEncoding] };
        }
    }

    /// Counts what is asked for next, before anything of it is written: steps, and words of shaders or pixels.
    /// Hands over what there is if that is enough.
    fn step(&mut self, steps: usize, work: u64) -> Result<(), Refused> {
        if self.steps >= STEPS || self.work >= WORK {
            self.hand_over()?;
        }
        self.steps = self.steps.saturating_add(steps);
        self.work = self.work.saturating_add(work);
        Ok(())
    }

    /// The encoder for copies of so many pixels.
    fn copies(&mut self, pixels: usize) -> Result<Object, Refused> {
        self.step(ENCODER, pixels as u64)?;
        if let Some(Encoder::Copy(encoder)) = &self.encoder {
            return Ok(encoder.clone());
        }
        self.end();
        let commands = self.commands()?;
        // SAFETY: commands that were not handed over yet, with no encoder open.
        let encoder: Option<Object> = unsafe { msg_send![&*commands, blitCommandEncoder] };
        let encoder = encoder.ok_or(Refused::Memory)?;
        self.encoder = Some(Encoder::Copy(encoder.clone()));
        Ok(encoder)
    }

    /// Hands over all that was asked for. Waits if too much is under way.
    pub fn flush(&mut self) -> Result<(), Refused> {
        autoreleasepool(|_| self.hand_over())
    }

    fn hand_over(&mut self) -> Result<(), Refused> {
        self.end();
        (self.fresh, self.steps, self.work) = (0, 0, 0);
        let commands = self.commands.take();
        if self.is_lost() {
            // What was asked for never runs.
            drop(commands);
            self.progress.lock().drop_unsent(self.sent);
            return Err(Refused::Lost);
        }
        let Some(commands) = commands else { return Ok(()) };
        self.sent += 1;
        let (number, progress, site) = (self.sent, self.progress.clone(), self.progress.site());
        crowd().begin(&site);
        let block = RcBlock::new(move |commands: *mut AnyObject| {
            // SAFETY: the system calls it with the commands, which have a status: 4 is done, 5 failed.
            let status: usize = if commands.is_null() { 5 } else { unsafe { msg_send![commands, status] } };
            let is_victim = !commands.is_null() && status != 4 && is_victim(commands);
            let ran = if commands.is_null() { 0.0 } else { time_of(commands) };
            crowd().end(&site);
            progress.ended(number, status == 4, is_fault(status == 4, is_victim, ran));
        });
        // SAFETY: the commands have no encoder open and were not handed over before. The block is copied
        // and called once, on another thread; all that it has can go there.
        unsafe {
            let () = msg_send![&*commands, addCompletedHandler: &*block];
            let () = msg_send![&*commands, commit];
        }
        self.wait_for(self.sent.saturating_sub(UNDER_WAY))
    }

    fn wait_for(&mut self, number: u64) -> Result<(), Refused> {
        if !self.is_lost() && !self.progress.wait(number) {
            self.lost = true;
        }
        if self.is_lost() {
            return Err(Refused::Lost);
        }
        Ok(())
    }

    /// Hands over all and waits until it is done.
    pub fn finish(&mut self) -> Result<(), Refused> {
        self.flush()?;
        self.wait_for(self.sent)
    }

    /// Counts memory that is to be made. If there is no room for it, waits until what was dropped is free.
    fn hold(&mut self, bytes: usize) -> Result<Held, Refused> {
        let bytes = bytes.max(LEAST);
        self.fresh = self.fresh.saturating_add(bytes);
        if self.fresh > FRESH {
            self.flush()?;
        }
        if let Some(held) = Held::new(bytes, &self.progress) {
            return Ok(held);
        }
        if self.progress.lock().resting.is_empty() {
            return Err(Refused::Memory);
        }
        self.finish()?;
        Held::new(bytes, &self.progress).ok_or(Refused::Memory)
    }

    // ----- buffers -----

    /// Memory that both processors see, with these bytes, or zeros for `Err`. Work that was asked for before may be
    /// handed over; what asks for this memory has to come before the `Held` is dropped.
    fn memory(&mut self, content: Result<&[u8], usize>) -> Result<(Object, Held), Refused> {
        let len = content.map_or_else(|n| n, <[u8]>::len).max(16);
        let held = self.hold(len)?;
        // SAFETY: a method of every device; the options say that both processors see it, and that no
        // one else follows who uses it. The length is not 0 and at most `MOST`.
        let made: Option<Object> = unsafe { msg_send![&*self.device, newBufferWithLength: len, options: 0usize] };
        let made = made.ok_or(Refused::Memory)?;
        // SAFETY: new memory of `len` bytes, which nobody else has.
        unsafe {
            let to: *mut c_void = msg_send![&*made, contents];
            if to.is_null() {
                return Err(Refused::Memory);
            }
            ptr::write_bytes(to.cast::<u8>(), 0, len);
            if let Ok(bytes) = content {
                ptr::copy_nonoverlapping(bytes.as_ptr(), to.cast::<u8>(), bytes.len());
            }
        }
        Ok((made, held))
    }

    /// A buffer with zeros.
    pub fn buffer(&mut self, len: usize) -> Result<Buffer, Refused> {
        let (object, held) = autoreleasepool(|_| self.memory(Err(len)))?;
        Ok(Buffer { object, len, used: Cell::new(0), highest: RefCell::default(), held })
    }

    /// A buffer with these bytes.
    pub fn buffer_with(&mut self, bytes: &[u8]) -> Result<Buffer, Refused> {
        let (object, held) = autoreleasepool(|_| self.memory(Ok(bytes)))?;
        Ok(Buffer { object, len: bytes.len(), used: Cell::new(0), highest: RefCell::default(), held })
    }

    /// Replaces a part of a buffer.
    pub fn write(&mut self, buffer: &mut Buffer, offset: usize, bytes: &[u8]) -> Result<(), Refused> {
        if !self.owns(buffer) || offset.checked_add(bytes.len()).is_none_or(|end| end > buffer.len) {
            return Err(Refused::Wrong);
        }
        if bytes.is_empty() {
            return Ok(());
        }
        if buffer.used.get() > self.progress.done() {
            // What was asked for before must still see the old bytes.
            (buffer.object, buffer.held) = autoreleasepool(|_| self.memory(Ok(buffer.bytes())))?;
            buffer.used.set(0);
        }
        buffer.highest.borrow_mut().clear();
        // SAFETY: the part lies in the memory of the buffer, which no work reads now, and which nobody
        // here looks at, as it is borrowed for this alone.
        unsafe {
            let to: *mut c_void = msg_send![&*buffer.object, contents];
            if to.is_null() {
                return Err(Refused::Memory);
            }
            ptr::copy_nonoverlapping(bytes.as_ptr(), to.cast::<u8>().add(offset), bytes.len());
        }
        Ok(())
    }

    // ----- pictures -----

    /// A picture with zeros in all of its levels, and with a depth of 1 if it is for depth.
    pub fn texture(&mut self, kind: Kind, width: u32, height: u32, levels: u32) -> Result<Texture, Refused> {
        let most = 32 - width.max(height).leading_zeros();
        let fits = (1..=MAX_SIDE).contains(&width) && (1..=MAX_SIDE).contains(&height) && (1..=most).contains(&levels);
        if !fits || (kind == Kind::Cube && width != height) || (kind == Kind::Depth && levels != 1) {
            return Err(Refused::Wrong);
        }
        let faces = if kind == Kind::Cube { 6 } else { 1 };
        let one = |l: u32| (width >> l).max(1) as usize * (height >> l).max(1) as usize * if kind == Kind::Depth { 5 } else { 4 };
        let bytes = (0..levels).map(one).sum::<usize>() * faces as usize;
        let held = self.hold(bytes)?;
        autoreleasepool(|_| {
            let descriptor = new(c"MTLTextureDescriptor").ok_or(Refused::Memory)?;
            let format = if kind == Kind::Depth { DEPTH_STENCIL } else { RGBA8 };
            // SAFETY: setters of the descriptor with numbers that they know: type 2 is flat, 5 a cube;
            // storage 2 is for the graphics processor alone; usage 1 and 4 are reading and drawing on.
            let object: Option<Object> = unsafe {
                let d = &*descriptor;
                let () = msg_send![d, setTextureType: if kind == Kind::Cube { 5usize } else { 2usize }];
                let () = msg_send![d, setPixelFormat: format];
                let () = msg_send![d, setWidth: width as usize];
                let () = msg_send![d, setHeight: height as usize];
                let () = msg_send![d, setMipmapLevelCount: levels as usize];
                let () = msg_send![d, setStorageMode: 2usize];
                let () = msg_send![d, setUsage: 5usize];
                msg_send![&*self.device, newTextureWithDescriptor: d]
            };
            let texture = Texture { object: object.ok_or(Refused::Memory)?, kind, width, height, levels, _held: held };
            // What was in the memory before is not for anyone to see.
            for level in 0..levels {
                for face in 0..faces {
                    let target = match kind {
                        Kind::Depth => Target { color: None, depth: Some(&texture) },
                        _ => Target { color: Some((&texture, Spot { level, face })), depth: None },
                    };
                    self.pass(&target, Some([0.0; 4]), Some(1.0), Some(0))?;
                }
            }
            self.end();
            Ok(texture)
        })
    }

    /// Replaces an area (x, y, width, height) with RGBA, line by line.
    pub fn upload(&mut self, texture: &Texture, at: Spot, area: [u32; 4], pixels: &[u8]) -> Result<(), Refused> {
        let [x, y, w, h] = area.map(|v| v as usize);
        if texture.kind == Kind::Depth || !texture.has(at, area) || pixels.len() != w * h * 4 {
            return Err(Refused::Wrong);
        }
        autoreleasepool(|_| {
            let (from, _held) = self.memory(Ok(pixels))?;
            let encoder = self.copies(w * h)?;
            // SAFETY: the area is in the level and the buffer has all of its bytes, as was checked. The
            // commands keep both.
            unsafe {
                let () = msg_send![
                    &*encoder,
                    copyFromBuffer: &*from,
                    sourceOffset: 0usize,
                    sourceBytesPerRow: w * 4,
                    sourceBytesPerImage: w * h * 4,
                    sourceSize: Three { x: w, y: h, z: 1 },
                    toTexture: &*texture.object,
                    destinationSlice: at.face as usize,
                    destinationLevel: at.level as usize,
                    destinationOrigin: Three { x, y, z: 0 }
                ];
            }
            Ok(())
        })
    }

    /// Copies a whole level to one of the same size in another picture.
    pub fn copy(&mut self, from: &Texture, at: Spot, to: &Texture, there: Spot) -> Result<(), Refused> {
        let size = from.level(at.level).ok_or(Refused::Wrong)?;
        let area = [0, 0, size.0, size.1];
        let depth = from.kind == Kind::Depth || to.kind == Kind::Depth;
        if depth || !from.has(at, area) || !to.has(there, area) || to.level(there.level) != Some(size) || ptr::eq(from, to) {
            return Err(Refused::Wrong);
        }
        autoreleasepool(|_| {
            let encoder = self.copies(size.0 as usize * size.1 as usize)?;
            // SAFETY: both levels have the size that is copied, and are not the same.
            unsafe {
                let () = msg_send![
                    &*encoder,
                    copyFromTexture: &*from.object,
                    sourceSlice: at.face as usize,
                    sourceLevel: at.level as usize,
                    sourceOrigin: Three { x: 0, y: 0, z: 0 },
                    sourceSize: Three { x: size.0 as usize, y: size.1 as usize, z: 1 },
                    toTexture: &*to.object,
                    destinationSlice: there.face as usize,
                    destinationLevel: there.level as usize,
                    destinationOrigin: Three { x: 0, y: 0, z: 0 }
                ];
            }
            Ok(())
        })
    }

    /// Makes the smaller levels from the largest.
    pub fn shrink(&mut self, texture: &Texture) -> Result<(), Refused> {
        if texture.kind == Kind::Depth {
            return Err(Refused::Wrong);
        }
        if texture.levels == 1 {
            return Ok(());
        }
        autoreleasepool(|_| {
            // Each level is a pass of its own.
            let faces = if texture.kind == Kind::Cube { 6 } else { 1 };
            self.step(ENCODER * faces * texture.levels as usize, 0)?;
            let encoder = self.copies(texture.width as usize * texture.height as usize * faces)?;
            // SAFETY: the picture has more than one level and a format that can be drawn on and smoothed.
            let () = unsafe { msg_send![&*encoder, generateMipmapsForTexture: &*texture.object] };
            Ok(())
        })
    }

    /// Reads an area (x, y, width, height) as RGBA, line by line, and waits for it.
    pub fn read(&mut self, texture: &Texture, at: Spot, area: [u32; 4]) -> Result<Vec<u8>, Refused> {
        let [x, y, w, h] = area.map(|v| v as usize);
        if texture.kind == Kind::Depth || !texture.has(at, area) {
            return Err(Refused::Wrong);
        }
        let len = w * h * 4;
        autoreleasepool(|_| {
            let (to, _held) = self.memory(Err(len))?;
            let encoder = self.copies(w * h)?;
            // SAFETY: the area is in the level, and the buffer has room for all of it.
            unsafe {
                let () = msg_send![
                    &*encoder,
                    copyFromTexture: &*texture.object,
                    sourceSlice: at.face as usize,
                    sourceLevel: at.level as usize,
                    sourceOrigin: Three { x, y, z: 0 },
                    sourceSize: Three { x: w, y: h, z: 1 },
                    toBuffer: &*to,
                    destinationOffset: 0usize,
                    destinationBytesPerRow: w * 4,
                    destinationBytesPerImage: len
                ];
            }
            self.hand_over()?;
            self.wait_for(self.sent)?;
            // SAFETY: memory of `len` bytes that were set when it was made. The work that wrote to it is
            // done, and nothing else has it.
            unsafe {
                let from: *mut c_void = msg_send![&*to, contents];
                if from.is_null() {
                    return Err(Refused::Memory);
                }
                Ok(std::slice::from_raw_parts(from.cast::<u8>(), len).to_vec())
            }
        })
    }

    /// Memory to [`show`](Self::show) in: `len` bytes behind a file that another process has sent.
    pub fn share(&self, file: &OwnedFd, len: usize) -> Result<Shared, Refused> {
        if len == 0 || len > MAX_SHEET || len % SHEET_PAGE != 0 {
            return Err(Refused::Wrong);
        }
        let memory = Map::new(file, len, true).map_err(|_| Refused::Memory)?;
        // SAFETY: a method of every device. The memory begins with a page and has whole ones, and stays until the buffer
        // and all work that writes to it are gone, see `Shared`; nobody has to be told when that is.
        let object: Option<Object> = autoreleasepool(|_| unsafe {
            let nobody: Option<&Block<dyn Fn(*mut c_void, usize)>> = None;
            msg_send![&*self.device, newBufferWithBytesNoCopy: memory.at.as_ptr(), length: len, options: 0usize, deallocator: nobody]
        });
        Ok(Shared { object: object.ok_or(Refused::Memory)?, memory: Some(memory), busy: Cell::new(false) })
    }

    /// Writes the largest level of a flat picture to such memory as RGBA, line by line, and waits for it.
    pub fn show(&mut self, texture: &Texture, to: &Shared) -> Result<(), Refused> {
        let (w, h) = (texture.width as usize, texture.height as usize);
        if texture.kind != Kind::Flat || to.memory.as_ref().is_none_or(|m| m.len < w * h * 4) {
            return Err(Refused::Wrong);
        }
        autoreleasepool(|_| {
            let encoder = self.copies(w * h)?;
            // SAFETY: the memory has room for all of it.
            unsafe {
                let () = msg_send![
                    &*encoder,
                    copyFromTexture: &*texture.object,
                    sourceSlice: 0usize,
                    sourceLevel: 0usize,
                    sourceOrigin: Three { x: 0, y: 0, z: 0 },
                    sourceSize: Three { x: w, y: h, z: 1 },
                    toBuffer: &*to.object,
                    destinationOffset: 0usize,
                    destinationBytesPerRow: w * 4,
                    destinationBytesPerImage: w * h * 4
                ];
            }
            to.busy.set(true);
            self.hand_over()?;
            self.wait_for(self.sent)?;
            to.busy.set(false);
            Ok(())
        })
    }

    /// How to read pictures. `shrunk` and `grown` are 0 for the nearest and 1 for smooth, `between` levels 0 for
    /// the largest level only, 1 for the nearest and 2 for smooth. `wrap` is for both directions: 0 the edge,
    /// 2 again, 3 mirrored.
    pub fn sampler(&mut self, shrunk: u8, grown: u8, between: u8, wrap: [u8; 2]) -> Result<Sampler, Refused> {
        let known = |v: u8| matches!(v, 0 | 2 | 3);
        if shrunk > 1 || grown > 1 || between > 2 || !known(wrap[0]) || !known(wrap[1]) {
            return Err(Refused::Wrong);
        }
        autoreleasepool(|_| {
            let descriptor = new(c"MTLSamplerDescriptor").ok_or(Refused::Memory)?;
            // SAFETY: setters of the descriptor with numbers that they know.
            let object: Option<Object> = unsafe {
                let d = &*descriptor;
                let () = msg_send![d, setMinFilter: usize::from(shrunk)];
                let () = msg_send![d, setMagFilter: usize::from(grown)];
                let () = msg_send![d, setMipFilter: usize::from(between)];
                let () = msg_send![d, setSAddressMode: usize::from(wrap[0])];
                let () = msg_send![d, setTAddressMode: usize::from(wrap[1])];
                msg_send![&*self.device, newSamplerStateWithDescriptor: d]
            };
            object.map(Sampler).ok_or(Refused::Memory)
        })
    }

    // ----- programs -----

    /// Compiles a program, on another thread. The error is for `getProgramInfoLog`.
    pub fn program(&mut self, linked: &Linked) -> Result<Program, String> {
        let (registers, cubes, work) = (linked.registers(), linked.samplers().clone(), linked.work());
        if registers.iter().any(|r| *r == 0 || *r > 4096) || cubes.iter().any(|c| c.len() > 16) {
            return Err("the program is too large".into());
        }
        let (device, source) = (self.device.clone(), linked.source().to_owned());
        // SAFETY: a device and the functions of a library may be used on any thread, one after the other or at
        // the same time.
        let (vertex, fragment) = unsafe { self.apart(move || functions(&device, &source)) }?;
        Ok(Program { vertex, fragment, registers, cubes, work })
    }

    /// Makes a program ready for drawing, on another thread.
    pub fn pipeline(&mut self, program: &Program, setup: &Setup) -> Result<Pipeline, String> {
        let wrong = || "the vertices cannot be read in this way".to_owned();
        let mut seen = [false; 16];
        for f in &setup.inputs {
            let place = seen.get_mut(f.location as usize).ok_or_else(wrong)?;
            let constant = f.stride == 0 && f.format == Format { number: Number::Float, count: 4 };
            let stepped = f.stride % 4 == 0 && f.stride <= 2048 && f.stride >= f.format.bytes();
            if std::mem::replace(place, true) || f.format.code().is_none() || !(constant || stepped) {
                return Err(wrong());
            }
        }
        if setup.blend.is_some_and(|b| b.color[0] > 4 || b.alpha[0] > 4 || b.color[1..].iter().chain(&b.alpha[1..]).any(|f| *f > 14)) {
            return Err(wrong());
        }
        let (device, vertex, fragment, own) = (self.device.clone(), program.vertex.clone(), program.fragment.clone(), setup.clone());
        // SAFETY: a device, functions and pipelines may be used on any thread, also at the same time.
        let object = unsafe { self.apart(move || pipeline(&device, &vertex, &fragment, &own)) }?;
        Ok(Pipeline { object, setup: setup.clone(), registers: program.registers, cubes: program.cubes.clone(), work: program.work })
    }

    /// Runs the compiler on a thread of its own, and gives up after a while. It cannot be stopped, so what takes
    /// too long goes on alone, and this page and site have no graphics processor any more. The time to wait for a slot is not
    /// part of it, and is nobody's fault.
    ///
    /// # Safety
    /// `work` with all that it has, and what it returns, may be used and dropped on another thread.
    unsafe fn apart<T: 'static>(&mut self, work: impl FnOnce() -> Result<T, String> + 'static) -> Result<T, String> {
        const LOST: &str = "earlier work failed or took too long";
        if self.is_lost() {
            return Err(LOST.into());
        }
        let slot = Slot::take(&self.progress.site(), QUEUE).ok_or("too many programs are being compiled")?;
        // While it waited, another context may have had trouble.
        if self.is_lost() {
            return Err(LOST.into());
        }
        let ticket = slot.0;
        let (to, from) = mpsc::sync_channel(1);
        let work = Carry(work);
        let run = move || {
            let _slot = slot;
            let work = work.open();
            // Nobody may wait for it any more.
            let _ = to.send(Carry(autoreleasepool(|_| work())));
        };
        std::thread::Builder::new().name("webgl-compiler".into()).spawn(run).map_err(|_| "there is no thread for the compiler")?;
        match from.recv_timeout(PATIENCE) {
            Ok(made) => made.open(),
            Err(_) => {
                self.lost = true;
                if Slot::give_up(ticket) {
                    self.progress.trouble();
                }
                Err("the program takes too long to compile".into())
            }
        }
    }

    /// What depth and stencil do: how to compare (0 never, 1 less, ... 7 always) and whether to write, and the
    /// front and back of the stencil, if it is on.
    pub fn depth_state(&mut self, compare: u8, write: bool, stencil: Option<[Stencil; 2]>) -> Result<DepthState, Refused> {
        let known = |s: &Stencil| s.compare <= 7 && s.fail <= 7 && s.depth_fail <= 7 && s.pass <= 7;
        if compare > 7 || stencil.is_some_and(|s| !s.iter().all(known)) {
            return Err(Refused::Wrong);
        }
        let side = |s: &Stencil| -> Option<Object> {
            let d = new(c"MTLStencilDescriptor")?;
            // SAFETY: setters of the descriptor with numbers that were checked.
            unsafe {
                let () = msg_send![&*d, setStencilCompareFunction: usize::from(s.compare)];
                let () = msg_send![&*d, setStencilFailureOperation: usize::from(s.fail)];
                let () = msg_send![&*d, setDepthFailureOperation: usize::from(s.depth_fail)];
                let () = msg_send![&*d, setDepthStencilPassOperation: usize::from(s.pass)];
                let () = msg_send![&*d, setReadMask: s.read];
                let () = msg_send![&*d, setWriteMask: s.write];
            }
            Some(d)
        };
        autoreleasepool(|_| {
            let d = new(c"MTLDepthStencilDescriptor").ok_or(Refused::Memory)?;
            // SAFETY: as above; the descriptor keeps both sides.
            let object: Option<Object> = unsafe {
                let () = msg_send![&*d, setDepthCompareFunction: usize::from(compare)];
                let () = msg_send![&*d, setDepthWriteEnabled: write];
                if let Some([front, back]) = &stencil {
                    let (front, back) = (side(front).ok_or(Refused::Memory)?, side(back).ok_or(Refused::Memory)?);
                    let () = msg_send![&*d, setFrontFaceStencil: &*front];
                    let () = msg_send![&*d, setBackFaceStencil: &*back];
                }
                msg_send![&*self.device, newDepthStencilStateWithDescriptor: &*d]
            };
            object.map(DepthState).ok_or(Refused::Memory)
        })
    }

    // ----- drawing -----

    /// Begins to draw on something. What is not cleared stays as it is.
    fn pass(&mut self, target: &Target, color: Option<[f64; 4]>, depth: Option<f64>, stencil: Option<u32>) -> Result<Object, Refused> {
        let (width, height) = target.size().ok_or(Refused::Wrong)?;
        self.step(ENCODER, u64::from(width) * u64::from(height))?;
        self.end();
        let commands = self.commands()?;
        let class = class(c"MTLRenderPassDescriptor").ok_or(Refused::Memory)?;
        let action = |clears: bool| if clears { 2usize } else { 1usize };
        // SAFETY: setters of the descriptor with a picture that can be drawn on, a level and a side that it has,
        // and numbers that they know: 1 is to load and to store, 2 to clear. The commands keep the pictures.
        let encoder: Option<Object> = unsafe {
            let d: Object = msg_send![class, renderPassDescriptor];
            if let Some((texture, spot)) = target.color {
                let colors: Object = msg_send![&*d, colorAttachments];
                let a = at(&colors, 0).ok_or(Refused::Memory)?;
                let () = msg_send![&*a, setTexture: &*texture.object];
                let () = msg_send![&*a, setLevel: spot.level as usize];
                let () = msg_send![&*a, setSlice: spot.face as usize];
                let () = msg_send![&*a, setLoadAction: action(color.is_some())];
                let () = msg_send![&*a, setStoreAction: 1usize];
                let [r, g, b, alpha] = color.unwrap_or_default();
                let () = msg_send![&*a, setClearColor: Color4 { r, g, b, a: alpha }];
            }
            if let Some(texture) = target.depth {
                let a: Object = msg_send![&*d, depthAttachment];
                let () = msg_send![&*a, setTexture: &*texture.object];
                let () = msg_send![&*a, setLoadAction: action(depth.is_some())];
                let () = msg_send![&*a, setStoreAction: 1usize];
                let () = msg_send![&*a, setClearDepth: depth.unwrap_or(1.0).clamp(0.0, 1.0)];
                let a: Object = msg_send![&*d, stencilAttachment];
                let () = msg_send![&*a, setTexture: &*texture.object];
                let () = msg_send![&*a, setLoadAction: action(stencil.is_some())];
                let () = msg_send![&*a, setStoreAction: 1usize];
                let () = msg_send![&*a, setClearStencil: stencil.unwrap_or(0) & 0xff];
            }
            msg_send![&*commands, renderCommandEncoderWithDescriptor: &*d]
        };
        let encoder = encoder.ok_or(Refused::Memory)?;
        self.encoder = Some(Encoder::Draw(encoder.clone(), target.key()));
        Ok(encoder)
    }

    /// Fills all of a target: with a color, a depth from 0 to 1, a stencil value.
    pub fn clear(&mut self, target: &Target, color: Option<[f64; 4]>, depth: Option<f64>, stencil: Option<u32>) -> Result<(), Refused> {
        if color.iter().flatten().chain(&depth).any(|v| !v.is_finite()) {
            return Err(Refused::Wrong);
        }
        autoreleasepool(|_| self.pass(target, color, depth, stencil).map(drop))
    }

    /// The work of a draw on an area of so many pixels, as far as it can be known before, or an error if it is
    /// too much. What it cannot know is how often each pixel is drawn.
    fn judge(&mut self, d: &Draw, pixels: u64) -> Result<u64, Refused> {
        let count = match d.vertices {
            Vertices::Row { count, .. } | Vertices::Listed { count, .. } => count,
        };
        let vertices = d.pipeline.work[0].max(16).saturating_mul(count.into());
        let work = vertices.saturating_add(d.pipeline.work[1].max(1).saturating_mul(pixels));
        if self.vertices.0.elapsed() >= Duration::from_secs(1) {
            self.vertices = (Instant::now(), 0);
        }
        let all = self.vertices.1.saturating_add(vertices);
        if count > MOST_VERTICES || work > MOST_WORK || all > MOST_VERTEX_WORK {
            return Err(Refused::Memory);
        }
        self.vertices.1 = all;
        Ok(work)
    }

    /// Draws. Every vertex that is read has to be in its buffer.
    pub fn draw(&mut self, d: &Draw) -> Result<(), Refused> {
        let setup = &d.pipeline.setup;
        let (width, height) = d.target.size().ok_or(Refused::Wrong)?;
        let fits = setup.has_color == d.target.color.is_some() && setup.has_depth == d.target.depth.is_some() && setup.inputs.len() == d.sources.len();
        if !fits || d.cull > 2 {
            return Err(Refused::Wrong);
        }
        for stage in 0..2 {
            let (own, cubes) = (d.textures[stage], &d.pipeline.cubes[stage]);
            let kinds = own.len() == cubes.len() && own.iter().zip(cubes).all(|(t, cube)| t.0.kind == if cube.form == Form::Cube { Kind::Cube } else { Kind::Flat });
            if !kinds || d.constants[stage].len() != d.pipeline.registers[stage] as usize * 4 {
                return Err(Refused::Wrong);
            }
        }
        // The highest vertex.
        let last = match d.vertices {
            Vertices::Row { count: 0, .. } | Vertices::Listed { count: 0, .. } => return Ok(()),
            Vertices::Row { first, count } => first.checked_add(count - 1).ok_or(Refused::Wrong)?,
            Vertices::Listed { buffer, offset, count, wide } => {
                if offset % if wide { 4 } else { 2 } != 0 || !self.owns(buffer) {
                    return Err(Refused::Wrong);
                }
                buffer.highest(offset, count as usize, wide).ok_or(Refused::Wrong)?
            }
        };
        for (fetch, source) in setup.inputs.iter().zip(d.sources) {
            let ok = match source {
                Source::Value(_) => fetch.stride == 0,
                Source::Buffer(buffer, offset) => {
                    let end = u64::from(last) * u64::from(fetch.stride) + u64::from(fetch.format.bytes()) + (*offset).min(MOST) as u64;
                    self.owns(buffer) && fetch.stride != 0 && offset % 4 == 0 && *offset <= buffer.len && end <= buffer.len as u64
                }
            };
            if !ok {
                return Err(Refused::Wrong);
            }
        }
        // What is cut off is not drawn; Metal wants the rest to be in the target.
        let [x, y, w, h] = d.scissor;
        let (right, bottom) = (x.saturating_add(w).min(width), y.saturating_add(h).min(height));
        if right <= x || bottom <= y {
            return Ok(());
        }
        let [vx, vy, vw, vh, near, far] = d.viewport;
        let sane = d.viewport.iter().all(|v| v.is_finite() && v.abs() <= 32768.0) && d.bias.iter().chain(&d.blend_color).all(|v| v.is_finite());
        if !sane || !(0.0..=1.0).contains(&near) || !(0.0..=1.0).contains(&far) {
            return Err(Refused::Wrong);
        }
        if vw <= 0.0 || vh <= 0.0 {
            return Ok(());
        }
        let work = self.judge(d, u64::from(right - x) * u64::from(bottom - y))?;
        autoreleasepool(|_| {
            self.step(1, 0)?;
            // Memory for constants may hand over what there is, so it comes first.
            let mut long: [Option<(Object, Held)>; 2] = [None, None];
            for (stage, long) in long.iter_mut().enumerate() {
                if std::mem::size_of_val(d.constants[stage]) > INLINE {
                    let bytes: Vec<u8> = d.constants[stage].iter().flat_map(|v| v.to_ne_bytes()).collect();
                    *long = Some(self.memory(Ok(&bytes))?);
                }
            }
            let open = match &self.encoder {
                Some(Encoder::Draw(encoder, key)) if *key == d.target.key() => Some(encoder.clone()),
                _ => None,
            };
            let encoder = match open {
                Some(encoder) => encoder,
                None => self.pass(&d.target, None, None, None)?,
            };
            let e = &*encoder;
            // Only now, as the memory or the pass may have handed over what was before.
            self.work = self.work.saturating_add(work);
            let now = self.sent + 1;
            // SAFETY: the encoder is open and draws on the target. The pipeline was made for such a target; all
            // that the program reads is bound: constants of the length that it knows, pictures of the right
            // kind, and buffers in which every vertex up to the highest index lies, as was checked. The
            // scissor lies in the target. The commands keep the objects, and bytes are copied.
            unsafe {
                let () = msg_send![e, setRenderPipelineState: &*d.pipeline.object];
                let () = msg_send![e, setDepthStencilState: &*d.depth.0];
                let () = msg_send![e, setViewport: View { x: vx, y: vy, w: vw, h: vh, near, far }];
                let () = msg_send![e, setScissorRect: Cut { x: x as usize, y: y as usize, w: (right - x) as usize, h: (bottom - y) as usize }];
                let () = msg_send![e, setCullMode: usize::from(d.cull)];
                let () = msg_send![e, setFrontFacingWinding: usize::from(d.front_is_left)];
                let () = msg_send![e, setStencilFrontReferenceValue: d.stencil[0], backReferenceValue: d.stencil[1]];
                let () = msg_send![e, setDepthBias: d.bias[0], slopeScale: d.bias[1], clamp: 0.0f32];
                let [r, g, b, a] = d.blend_color;
                let () = msg_send![e, setBlendColorRed: r, green: g, blue: b, alpha: a];
                for (stage, long) in long.iter().enumerate() {
                    let short = d.constants[stage];
                    let (at, len) = (short.as_ptr().cast::<c_void>(), std::mem::size_of_val(short));
                    match (stage, long) {
                        (0, None) => msg_send![e, setVertexBytes: at, length: len, atIndex: 0usize],
                        (0, Some((b, _))) => msg_send![e, setVertexBuffer: &**b, offset: 0usize, atIndex: 0usize],
                        (_, None) => msg_send![e, setFragmentBytes: at, length: len, atIndex: 0usize],
                        (_, Some((b, _))) => msg_send![e, setFragmentBuffer: &**b, offset: 0usize, atIndex: 0usize],
                    }
                    for (i, (texture, sampler)) in d.textures[stage].iter().enumerate() {
                        if stage == 0 {
                            let () = msg_send![e, setVertexTexture: &*texture.object, atIndex: i];
                            let () = msg_send![e, setVertexSamplerState: &*sampler.0, atIndex: i];
                        } else {
                            let () = msg_send![e, setFragmentTexture: &*texture.object, atIndex: i];
                            let () = msg_send![e, setFragmentSamplerState: &*sampler.0, atIndex: i];
                        }
                    }
                }
                for (fetch, source) in setup.inputs.iter().zip(d.sources) {
                    let place = FIRST_BUFFER + fetch.location as usize;
                    match source {
                        Source::Buffer(buffer, offset) => {
                            buffer.used.set(now);
                            let () = msg_send![e, setVertexBuffer: &*buffer.object, offset: *offset, atIndex: place];
                        }
                        Source::Value(v) => {
                            let () = msg_send![e, setVertexBytes: v.as_ptr().cast::<c_void>(), length: 16usize, atIndex: place];
                        }
                    }
                }
                let shape = d.shape as usize;
                match d.vertices {
                    Vertices::Row { first, count } => {
                        let () = msg_send![e, drawPrimitives: shape, vertexStart: first as usize, vertexCount: count as usize];
                    }
                    Vertices::Listed { buffer, offset, count, wide } => {
                        buffer.used.set(now);
                        let () = msg_send![
                            e,
                            drawIndexedPrimitives: shape,
                            indexCount: count as usize,
                            indexType: usize::from(wide),
                            indexBuffer: &*buffer.object,
                            indexBufferOffset: offset
                        ];
                    }
                }
            }
            Ok(())
        })
    }
}

/// The right to compile a program, by its number.
struct Slot(u64);

/// Programs that are being compiled in the whole process.
struct Compiling {
    next: u64,
    /// Those that somebody waits for, each with its site, and whether one of another site was left at any time meanwhile.
    now: Vec<(u64, Trouble, bool)>,
    /// Those that took too long, with their sites.
    left: Vec<(u64, Trouble)>,
}

static COMPILING: Mutex<Compiling> = Mutex::new(Compiling { next: 0, now: Vec::new(), left: Vec::new() });
static COMPILED: Condvar = Condvar::new();

fn compiling() -> MutexGuard<'static, Compiling> {
    COMPILING.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Slot {
    /// Waits for a free one. A site has one at a time, so that it cannot take them all.
    fn take(site: &Trouble, patience: Duration) -> Option<Slot> {
        let is_full = |c: &mut Compiling| c.left.len() < LEFT_ALONE && (c.now.len() >= COMPILERS || c.now.iter().any(|n| n.1.is_same(site)));
        let (mut c, late) = COMPILED.wait_timeout_while(compiling(), patience, is_full).unwrap_or_else(PoisonError::into_inner);
        if late.timed_out() || c.left.len() >= LEFT_ALONE {
            return None;
        }
        c.next += 1;
        let ticket = c.next;
        let is_hindered = c.left.iter().any(|l| !l.1.is_same(site));
        c.now.push((ticket, site.clone(), is_hindered));
        Some(Slot(ticket))
    }

    /// Nobody waits for this one any more, so others need not wait for it either. Returns whether its site is to blame: not if
    /// it may have waited for one of another site that hangs.
    fn give_up(ticket: u64) -> bool {
        let mut c = compiling();
        let mut is_fault = false;
        if let Some(i) = c.now.iter().position(|n| n.0 == ticket) {
            let (_, site, is_hindered) = c.now.swap_remove(i);
            c.now.iter_mut().filter(|n| !n.1.is_same(&site)).for_each(|n| n.2 = true);
            c.left.push((ticket, site));
            is_fault = !is_hindered;
        }
        COMPILED.notify_all();
        is_fault
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut c = compiling();
        c.now.retain(|n| n.0 != self.0);
        c.left.retain(|n| n.0 != self.0);
        COMPILED.notify_all();
    }
}

/// Something that goes to another thread.
struct Carry<T>(T);

// SAFETY: only `Gpu::apart` makes one, whose caller answers for what is in it.
unsafe impl<T> Send for Carry<T> {}

impl<T> Carry<T> {
    /// Takes all of it, so that a closure has the whole and not only the part that cannot be sent.
    fn open(self) -> T {
        self.0
    }
}

/// The functions `vs` and `fs` of a text.
fn functions(device: &AnyObject, source: &str) -> Result<(Object, Object), String> {
    let options = new(c"MTLCompileOptions").ok_or("there is no compiler")?;
    let source = string(source);
    let mut error: *mut AnyObject = ptr::null_mut();
    // SAFETY: setters that take a bool. The compiler takes a text, the options and a place for an
    // error, which belongs to the pool around this.
    let library: Option<Object> = unsafe {
        // Numbers that are none must stay what they are.
        let () = msg_send![&*options, setFastMathEnabled: false];
        let () = msg_send![&*options, setPreserveInvariance: true];
        msg_send![device, newLibraryWithSource: &*source, options: &*options, error: &mut error]
    };
    let Some(library) = library else { return Err(why(error)) };
    let function = |name: &str| -> Result<Object, String> {
        let name = string(name);
        // SAFETY: a method of every library, which takes a text.
        let found: Option<Object> = unsafe { msg_send![&*library, newFunctionWithName: &*name] };
        found.ok_or_else(|| "the program has no entry".into())
    };
    Ok((function("vs")?, function("fs")?))
}

/// A pipeline for a setup that was checked.
fn pipeline(device: &AnyObject, vertex: &AnyObject, fragment: &AnyObject, setup: &Setup) -> Result<Object, String> {
    let wrong = || "the vertices cannot be read in this way".to_owned();
    let none = || "there is no memory".to_owned();
    let d = new(c"MTLRenderPipelineDescriptor").ok_or_else(none)?;
    let mut error: *mut AnyObject = ptr::null_mut();
    // SAFETY: setters of descriptors with numbers that were checked: formats, steps (0 for the same
    // everywhere, 1 for each vertex), factors and operations. There are 31 places for
    // attributes and buffers, and at most 8 + 16 are in use.
    let object: Option<Object> = unsafe {
        let () = msg_send![&*d, setVertexFunction: vertex];
        let () = msg_send![&*d, setFragmentFunction: fragment];
        if !setup.inputs.is_empty() {
            let vertices = new(c"MTLVertexDescriptor").ok_or_else(none)?;
            let attributes: Object = msg_send![&*vertices, attributes];
            let layouts: Object = msg_send![&*vertices, layouts];
            for f in &setup.inputs {
                let location = f.location as usize;
                let buffer = FIRST_BUFFER + location;
                let attribute = at(&attributes, location).ok_or_else(none)?;
                let () = msg_send![&*attribute, setFormat: f.format.code().ok_or_else(wrong)?];
                let () = msg_send![&*attribute, setOffset: 0usize];
                let () = msg_send![&*attribute, setBufferIndex: buffer];
                let layout = at(&layouts, buffer).ok_or_else(none)?;
                let () = msg_send![&*layout, setStride: if f.stride == 0 { 16usize } else { f.stride as usize }];
                let () = msg_send![&*layout, setStepFunction: usize::from(f.stride != 0)];
                let () = msg_send![&*layout, setStepRate: usize::from(f.stride != 0)];
            }
            let () = msg_send![&*d, setVertexDescriptor: &*vertices];
        }
        if setup.has_color {
            let colors: Object = msg_send![&*d, colorAttachments];
            let color = at(&colors, 0).ok_or_else(none)?;
            let () = msg_send![&*color, setPixelFormat: RGBA8];
            let mask = setup.mask.iter().fold(0usize, |m, on| m << 1 | usize::from(*on));
            let () = msg_send![&*color, setWriteMask: mask];
            if let Some(b) = setup.blend {
                let n = |v: u8| usize::from(v);
                let () = msg_send![&*color, setBlendingEnabled: true];
                let () = msg_send![&*color, setRgbBlendOperation: n(b.color[0])];
                let () = msg_send![&*color, setSourceRGBBlendFactor: n(b.color[1])];
                let () = msg_send![&*color, setDestinationRGBBlendFactor: n(b.color[2])];
                let () = msg_send![&*color, setAlphaBlendOperation: n(b.alpha[0])];
                let () = msg_send![&*color, setSourceAlphaBlendFactor: n(b.alpha[1])];
                let () = msg_send![&*color, setDestinationAlphaBlendFactor: n(b.alpha[2])];
            }
        }
        if setup.has_depth {
            let () = msg_send![&*d, setDepthAttachmentPixelFormat: DEPTH_STENCIL];
            let () = msg_send![&*d, setStencilAttachmentPixelFormat: DEPTH_STENCIL];
        }
        msg_send![device, newRenderPipelineStateWithDescriptor: &*d, error: &mut error]
    };
    object.ok_or_else(|| why(error))
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // An encoder must not go while it is open.
        autoreleasepool(|_| self.end());
        // What was not handed over never runs, so nothing waits for it.
        self.progress.lock().drop_unsent(self.sent);
        // A page that makes one after the other must not have more under way than with one. After a hang, which this
        // finds, there is no other.
        if !self.is_lost() {
            self.progress.wait(self.sent);
        }
    }
}

/// Whether the site is to blame for work that ended `well` or not and `ran` for so many seconds. That time is its own, whoever else was
/// there.
fn is_fault(well: bool, is_victim: bool, ran: f64) -> bool {
    ran > PATIENCE.as_secs_f64() || !(well || is_victim)
}

/// The seconds that the graphics processor was at some work.
fn time_of(commands: *mut AnyObject) -> f64 {
    // SAFETY: commands that ended, which have both times, in seconds.
    let (begun, ended): (f64, f64) = unsafe { (msg_send![commands, GPUStartTime], msg_send![commands, GPUEndTime]) };
    ended - begun
}

/// Whether work failed only because that of someone else did. The system says so in its text. It also ignores work for a
/// while after some that failed; whose that was is noted then.
fn is_victim(commands: *mut AnyObject) -> bool {
    // SAFETY: commands that ended, which the system still has; `error` is an `NSError` or null.
    autoreleasepool(|_| unsafe {
        let error: *mut AnyObject = msg_send![commands, error];
        !error.is_null() && ["InnocentVictim", "SubmissionsIgnored"].iter().any(|w| why(error).contains(w))
    })
}

/// What an `NSError` says. It has names of our own only, never text of a page.
fn why(error: *mut AnyObject) -> String {
    if error.is_null() {
        return "the program cannot run here".into();
    }
    // SAFETY: an `NSError` that the pool around this still has, and the method of it that gives a text.
    unsafe {
        let text: Option<Object> = msg_send![error, localizedDescription];
        text.and_then(|t| text_of(&t)).unwrap_or_else(|| "the program cannot run here".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn progress(trouble: &Trouble) -> Arc<Progress> {
        Arc::new(Progress { troubles: vec![trouble.clone()], ..Progress::default() })
    }

    /// `None` where there is no graphics processor, as on some machines that only build.
    fn gpu(trouble: &Trouble) -> Option<Gpu> {
        allow();
        let made = Gpu::open(&[trouble.clone()]);
        if made.is_none() {
            eprintln!("there is no graphics processor: nothing was tested");
        }
        made
    }

    #[test]
    fn memory_counts_until_no_work_uses_it() {
        let progress = progress(&Trouble::default());
        let (a, b) = (Held::new(1000, &progress).unwrap(), Held::new(500, &progress).unwrap());
        drop(a);
        assert_eq!(progress.lock().bytes, 500, "no work was there");
        progress.lock().now = 2;
        drop(b);
        assert_eq!(progress.lock().bytes, 500);
        progress.ended(1, true, false);
        assert_eq!(progress.lock().bytes, 500);
        progress.ended(2, true, false);
        assert_eq!(progress.lock().bytes, 0);
        assert!(Held::new(MOST + 1, &progress).is_none());
        assert_eq!(progress.lock().bytes, 0);
    }

    #[test]
    fn work_that_never_runs_holds_nothing() {
        let progress = progress(&Trouble::default());
        let held = Held::new(1000, &progress).unwrap();
        progress.lock().now = 1;
        drop(held);
        progress.lock().drop_unsent(0);
        assert_eq!(progress.lock().bytes, 0);
    }

    #[test]
    fn trouble_is_noted_whoever_waits() {
        let trouble = Trouble::default();
        let progress = progress(&trouble);
        progress.ended(1, true, false);
        assert!(progress.wait(1) && !trouble.is_noted());
        progress.ended(2, false, true);
        assert!(trouble.is_noted() && !progress.wait(2));
        allow();
        assert!(Gpu::open(&[Trouble::default(), trouble]).is_none());
    }

    #[test]
    fn many_small_steps_are_handed_over() {
        let Some(mut gpu) = gpu(&Trouble::default()) else { return };
        let texture = gpu.texture(Kind::Flat, 1, 1, 1).unwrap();
        let target = Target { color: Some((&texture, Spot::default())), depth: None };
        for _ in 0..STEPS {
            gpu.clear(&target, Some([0.0; 4]), None, None).unwrap();
        }
        assert!(gpu.sent >= ENCODER as u64 - 1, "clears: {}", gpu.sent);
        let before = gpu.sent;
        for _ in 0..STEPS {
            gpu.upload(&texture, Spot::default(), [0, 0, 1, 1], &[1; 4]).unwrap();
        }
        assert!(gpu.sent > before, "uploads");
        assert!(gpu.bytes() <= (UNDER_WAY as usize + 2) * STEPS * LEAST);
        gpu.finish().unwrap();
        assert_eq!(gpu.bytes(), LEAST, "only the picture");
    }

    #[test]
    fn dropped_memory_makes_room_when_it_is_free() {
        let Some(mut gpu) = gpu(&Trouble::default()) else { return };
        // Together far more than one may have.
        for _ in 0..12 {
            let texture = gpu.texture(Kind::Flat, 8192, 4096, 1).unwrap();
            assert!(gpu.bytes() <= MOST);
            drop(texture);
        }
        let _one = gpu.texture(Kind::Flat, 8192, 8192, 1).unwrap();
        let _two = gpu.texture(Kind::Flat, 8192, 8192, 1).unwrap();
        assert_eq!(gpu.texture(Kind::Flat, 8192, 8192, 1).err(), Some(Refused::Memory));
        assert!(!gpu.is_lost());
    }

    #[test]
    fn who_fails_with_others_is_not_blamed() {
        let trouble = Trouble::default();
        let progress = progress(&trouble);
        progress.ended(1, false, false);
        assert!(!progress.wait(1) && !trouble.is_noted());
    }

    #[test]
    fn long_work_is_a_fault_also_among_others() {
        assert!(!is_fault(true, false, 0.01) && !is_fault(false, true, 0.01) && is_fault(false, false, 0.01));
        assert!(is_fault(true, false, 5.5) && is_fault(false, true, 5.5));
        // A time that is none blames nobody.
        assert!(!is_fault(true, false, f64::NAN));
        let trouble = Trouble::default();
        let progress = progress(&trouble);
        progress.ended(1, true, true);
        assert!(trouble.is_noted() && progress.wait(1));
    }

    #[test]
    fn a_site_is_alone_only_if_nobody_else_was_there() {
        let (a, b, begun) = (Trouble::default(), Trouble::default(), Instant::now());
        let mut crowd = Crowd::default();
        crowd.begin(&a);
        crowd.begin(&a);
        assert_eq!(crowd.alone(&a, begun), Some(begun));
        assert_eq!(crowd.alone(&b, begun), None);
        crowd.begin(&b);
        assert_eq!(crowd.alone(&a, begun), None);
        crowd.end(&b);
        // Its time begins again.
        assert!(crowd.alone(&a, begun).unwrap() > begun);
        crowd.end(&a);
        crowd.end(&a);
        assert!(crowd.list.is_empty());
    }

    /// Those that take slots or hang come one after the other, as there are few in the process.
    static SLOTS: Mutex<()> = Mutex::new(());

    #[test]
    fn a_site_has_one_compiler_at_a_time() {
        let _alone = SLOTS.lock().unwrap_or_else(PoisonError::into_inner);
        // The compiler that another test left alone is still there for some seconds, and would be to blame.
        let begun = Instant::now();
        while !compiling().left.is_empty() && begun.elapsed() < PATIENCE * 3 {
            std::thread::sleep(Duration::from_millis(10));
        }
        let (a, b, c) = (Trouble::default(), Trouble::default(), Trouble::default());
        let short = Duration::from_millis(50);
        let one = Slot::take(&a, QUEUE).unwrap();
        assert!(Slot::take(&a, short).is_none());
        let two = Slot::take(&b, QUEUE).unwrap();
        assert!(Slot::take(&c, short).is_none());
        // Waiting is nobody's fault.
        assert!(![&a, &b, &c].iter().any(|t| t.is_noted()));
        // One that hangs is not in the way of others.
        assert!(Slot::give_up(one.0));
        let three = Slot::take(&c, QUEUE).unwrap();
        // Those that compiled meanwhile may have waited for it.
        assert!(!Slot::give_up(two.0) && !Slot::give_up(three.0));
        drop((one, two, three));
        // Many that hang are the end of it, without a wait. Another test may have left one.
        let mut left = Vec::new();
        while let Some(slot) = Slot::take(&a, short) {
            Slot::give_up(slot.0);
            left.push(slot);
        }
        assert!((LEFT_ALONE - 1..=LEFT_ALONE).contains(&left.len()));
        let begun = Instant::now();
        assert!(Slot::take(&b, QUEUE).is_none() && begun.elapsed() < QUEUE / 2);
        drop(left);
        assert!(Slot::take(&b, short).is_some());
    }

    /// The sequence of review 16: contexts that were opened before the trouble.
    #[test]
    fn trouble_ends_what_is_open() {
        let (site, others) = (Trouble::default(), Trouble::default());
        let Some(mut one) = gpu(&site) else { return };
        let mut two = Gpu::open(&[Trouble::default(), site.clone()]).unwrap();
        let mut other = Gpu::open(&[Trouble::default(), others]).unwrap();
        let texture = two.texture(Kind::Flat, 4, 4, 1).unwrap();
        two.clear(&Target { color: Some((&texture, Spot::default())), depth: None }, Some([0.0; 4]), None, None).unwrap();
        let sent = two.sent;
        // As if work of the first one had hung.
        one.progress.ended(1, false, true);
        assert!(one.is_lost() && two.is_lost() && !other.is_lost());
        assert_eq!(two.flush(), Err(Refused::Lost));
        assert_eq!(two.sent, sent, "nothing was handed over");
        assert_eq!(two.clear(&Target { color: Some((&texture, Spot::default())), depth: None }, None, None, None), Err(Refused::Lost));
        assert!(two.program(&crate::shader::filler()).is_err());
        assert_eq!(one.finish(), Err(Refused::Lost));
        other.finish().unwrap();
    }

    #[test]
    fn a_compiler_that_hangs_is_left_alone() {
        let _alone = SLOTS.lock().unwrap_or_else(PoisonError::into_inner);
        let trouble = Trouble::default();
        let Some(mut gpu) = gpu(&trouble) else { return };
        let mut second = Gpu::open(&[trouble.clone()]).unwrap();
        let begun = Instant::now();
        // SAFETY: it has nothing.
        let made = unsafe {
            gpu.apart(|| {
                std::thread::sleep(PATIENCE * 2);
                Ok(())
            })
        };
        assert!(made.is_err() && begun.elapsed() < PATIENCE * 2);
        assert!(trouble.is_noted());
        // The next one does not even begin.
        let begun = Instant::now();
        assert!(gpu.program(&crate::shader::filler()).is_err());
        assert!(second.program(&crate::shader::filler()).is_err() && second.is_lost());
        assert!(begun.elapsed() < PATIENCE / 2);
        // Another site has its slot at once.
        let mut other = Gpu::open(&[Trouble::default()]).unwrap();
        assert!(other.program(&crate::shader::filler()).is_ok());
    }
}
