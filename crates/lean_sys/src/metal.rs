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
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use block2::{Block, RcBlock};
use objc2::encode::{Encode, Encoding};
use objc2::msg_send;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyClass, AnyObject};

use crate::mac_app::{string, text_of};
use crate::shader::{self, block_slot, Base, Form, Linked, Stage, CAPTURE_SLOTS};
use crate::sheet::{imp::Map, MAX_SHEET, SHEET_PAGE};
use crate::Trouble;

mod pixels;
mod plane;
pub use pixels::Pixels;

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

/// Colors that one can draw at once, and the bytes that a pixel of all may have.
pub const COLORS: usize = 8;
const MOST_COLOR: u32 = 64;
/// Vertices of one draw with all of its instances.
const MOST_INSTANCED: u64 = 1 << 28;
/// Layers of a picture, and the longest side of a solid one.
pub const MAX_LAYERS: u32 = 2048;
pub const MAX_SOLID: u32 = 2048;
/// Places in the buffer of a [`Query`], one for each pass.
const PLACES: usize = 512;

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
    ($name:ident $fields:tt) => {
        plain!($name $fields, "?");
    };
    ($name:ident { $($field:ident: $kind:ty),* }, $tag:literal) => {
        #[repr(C)]
        #[derive(Clone, Copy)]
        // Only the system reads them.
        #[allow(dead_code)]
        struct $name { $($field: $kind),* }
        // SAFETY: C layout with the system struct tag ("?" for anonymous structs).
        unsafe impl Encode for $name {
            const ENCODING: Encoding = Encoding::Struct($tag, &[$(<$kind>::ENCODING),*]);
        }
    };
}
// `MTLOrigin` and `MTLSize`, `MTLClearColor`, `MTLViewport`, `MTLScissorRect`, `NSRange`
plain!(Three { x: usize, y: usize, z: usize });
plain!(Color4 { r: f64, g: f64, b: f64, a: f64 });
plain!(View { x: f64, y: f64, w: f64, h: f64, near: f64, far: f64 });
plain!(Cut { x: usize, y: usize, w: usize, h: usize });
plain!(Range { at: usize, len: usize }, "_NSRange");

#[test]
fn texture_view_ranges_match_nsrange() {
    use std::mem::{align_of, offset_of, size_of};

    assert_eq!(Range::ENCODING.to_string(), "{_NSRange=QQ}");
    assert_eq!(size_of::<Range>(), 16);
    assert_eq!(align_of::<Range>(), 8);
    assert_eq!(offset_of!(Range, at), 0);
    assert_eq!(offset_of!(Range, len), 8);
}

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
    /// The last work that uses it, and the last that writes to it.
    used: Cell<u64>,
    written: Cell<u64>,
    /// The highest index in a part of it: offset, count, whether they have 32 bits and whether the last number means a cut.
    highest: RefCell<HashMap<(usize, usize, bool, bool), Option<u32>>>,
    held: Held,
}

impl Buffer {
    /// How many bytes it has.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether it has none.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Its bytes. There are none while the graphics processor may still write to it; see [`Gpu::settle`].
    pub fn bytes(&self) -> &[u8] {
        if self.len == 0 || self.written.get() > self.held.own.done() {
            return &[];
        }
        // SAFETY: shared memory of at least `len` bytes that were all set when it was made. It is
        // only written by `Gpu::write` and `Gpu::capture`, which want it for themselves alone, and by work that is done.
        unsafe {
            let at: *mut c_void = msg_send![&*self.object, contents];
            if at.is_null() {
                return &[];
            }
            std::slice::from_raw_parts(at.cast::<u8>(), self.len)
        }
    }

    /// The highest of `count` indices from byte `offset` on, or `None` if they are not all in it.
    /// They have 32 bits if `wide`, or else 16. With `cuts` the last number is no index; if there is no other, it is 0.
    pub fn highest(&self, offset: usize, count: usize, wide: bool, cuts: bool) -> Option<u32> {
        let key = (offset, count, wide, cuts);
        if let Some(known) = self.highest.borrow().get(&key) {
            return *known;
        }
        let size = if wide { 4 } else { 2 };
        let part = self.bytes().get(offset..offset.checked_add(count.checked_mul(size)?)?)?;
        let most = if wide {
            part.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).filter(|i| !cuts || *i != u32::MAX).max()
        } else {
            part.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).filter(|i| !cuts || *i != u16::MAX).max().map(u32::from)
        };
        let most = most.or((cuts && count > 0).then_some(0));
        let mut known = self.highest.borrow_mut();
        if known.len() >= 1024 {
            known.clear();
        }
        known.insert(key, most);
        most
    }
}

/// What a [`Texture`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct Plan {
    pub form: Form,
    pub pixels: Pixels,
    pub width: u32,
    pub height: u32,
    /// Layers of [`Form::Layers`], the third side of [`Form::Solid`], or 1.
    pub deep: u32,
    pub levels: u32,
    /// Places in each pixel that are drawn: 1, 2 or 4. With more than one it can only be drawn on.
    pub samples: u32,
}

impl Plan {
    /// A flat one with one level.
    pub fn flat(pixels: Pixels, width: u32, height: u32) -> Plan {
        Plan { form: Form::Flat, pixels, width, height, deep: 1, levels: 1, samples: 1 }
    }

    /// Width, height and slices of a level.
    fn level(&self, level: u32) -> Option<[u32; 3]> {
        let side = |v: u32| v.checked_shr(level).unwrap_or(0).max(1);
        let slices = match self.form {
            Form::Flat => 1,
            Form::Cube => 6,
            Form::Layers => self.deep,
            Form::Solid => side(self.deep),
        };
        (level < self.levels).then(|| [side(self.width), side(self.height), slices])
    }

    /// Whether there can be one, and its bytes.
    fn bytes(&self) -> Option<usize> {
        let Plan { form, pixels, width, height, deep, levels, samples } = *self;
        let side = if form == Form::Solid { MAX_SOLID } else { MAX_SIDE };
        let third = match form {
            Form::Layers => MAX_LAYERS,
            Form::Solid => MAX_SOLID,
            _ => 1,
        };
        let longest = width.max(height).max(if form == Form::Solid { deep } else { 1 });
        let sides = (1..=side).contains(&width) && (1..=side).contains(&height) && (1..=third).contains(&deep);
        if !sides || !(1..=32 - longest.leading_zeros()).contains(&levels) || form == Form::Cube && width != height {
            return None;
        }
        let many = samples != 1;
        if many && (!matches!(samples, 2 | 4) || form != Form::Flat || levels != 1 || !(pixels.draws() || pixels.has_depth())) {
            return None;
        }
        // Solid ones cannot have depths, nor most of the blocks.
        if form == Form::Solid && (pixels.has_depth() || pixels.is_packed()) {
            return None;
        }
        let one = |l: u32| self.level(l).map_or(0, |[w, h, d]| pixels.size(w, h).saturating_mul(d as usize));
        Some((0..levels).fold(0usize, |all, l| all.saturating_add(one(l))).saturating_mul(samples as usize))
    }
}

/// A picture that the graphics processor has. Line 0 is where `t` is 0.
pub struct Texture {
    object: Object,
    plan: Plan,
    // All parts of one have the same memory.
    held: Rc<Held>,
}

impl Texture {
    /// Width and height of the largest level.
    pub fn size(&self) -> (u32, u32) {
        (self.plan.width, self.plan.height)
    }
    /// How many levels there are.
    pub fn levels(&self) -> u32 {
        self.plan.levels
    }
    /// All about it.
    pub fn plan(&self) -> Plan {
        self.plan
    }

    /// Whether a sampler of a program can read it.
    fn fits(&self, s: shader::Sampler) -> bool {
        let kind = match s.reads {
            shader::Reads::Shadow => self.plan.pixels.has_depth(),
            shader::Reads::Float => self.plan.pixels.base() == Base::Float,
            shader::Reads::Int => self.plan.pixels.base() == Base::Int,
            shader::Reads::Uint => self.plan.pixels.base() == Base::Uint,
        };
        kind && self.plan.form == s.form && self.plan.samples == 1
    }

    /// Whether an area of a level is in it, and not empty.
    fn has(&self, at: Spot, area: [u32; 4]) -> bool {
        self.has_all(at, area, 1)
    }

    /// The same for so many slices from the first one on.
    fn has_all(&self, at: Spot, [x, y, w, h]: [u32; 4], deep: u32) -> bool {
        let within = |v: u32, len: u32, side: u32| len > 0 && v.checked_add(len).is_some_and(|end| end <= side);
        self.plan.level(at.level).is_some_and(|s| within(x, w, s[0]) && within(y, h, s[1]) && within(at.face, deep, s[2]))
    }

    /// Whether an area begins and ends with blocks, or at the edge.
    fn has_blocks(&self, at: Spot, [x, y, w, h]: [u32; 4]) -> bool {
        let (wide, high) = self.plan.pixels.block();
        let ends = |from: u32, len: u32, block: u32, side: u32| from % block == 0 && (len % block == 0 || from.saturating_add(len) == side);
        self.plan.level(at.level).is_some_and(|s| ends(x, w, wide, s[0]) && ends(y, h, high, s[1]))
    }

    /// The slice and the plane of Metal: a solid picture has only one slice.
    fn slice(&self, at: Spot) -> (usize, usize) {
        if self.plan.form == Form::Solid { (0, at.face as usize) } else { (at.face as usize, 0) }
    }
}

/// A level, and a side of a cube, a layer, or how far in a solid picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Spot {
    /// 0 for the largest.
    pub level: u32,
    /// 0 for what is flat.
    pub face: u32,
}

/// How to read pictures.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Reading {
    /// 0 for the nearest pixel and 1 for smooth, where the picture is smaller than it was, and where it is larger.
    pub shrunk: u8,
    /// See above.
    pub grown: u8,
    /// Between levels: 0 for the largest only, 1 for the nearest and 2 for smooth.
    pub between: u8,
    /// In each direction: 0 the edge, 2 again, 3 mirrored.
    pub wrap: [u8; 3],
    /// The bits of the first and of the last level, as floats.
    pub levels: [u32; 2],
    /// For depths, whether they pass: 0 never, 1 less, ... 7 always.
    pub compare: Option<u8>,
    /// How many places it may read where it is seen from the side, 1 to 16.
    pub tilt: u8,
}

impl Reading {
    /// Without anything special.
    pub fn plain(shrunk: u8, grown: u8, between: u8, wrap: [u8; 3]) -> Reading {
        Reading { shrunk, grown, between, wrap, levels: [0f32.to_bits(), 1000f32.to_bits()], compare: None, tilt: 1 }
    }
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
    /// What writes vertices into buffers.
    capture: Option<Object>,
    outputs: Vec<Option<Base>>,
    needs: Rc<Needs>,
}

/// What has to be there when a program runs.
struct Needs {
    registers: [u32; 2],
    samplers: [Vec<shader::Sampler>; 2],
    /// The bytes of each block, in the order of their numbers.
    blocks: [Vec<u32>; 2],
    /// Words for a vertex in each of the buffers that it writes.
    strides: Vec<u32>,
    work: [u64; 2],
}

/// Where one input of a vertex function comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Fetch {
    /// Its number in the program.
    pub location: u32,
    /// How the numbers are written.
    pub format: Format,
    /// Bytes from one vertex to the next, a multiple of 4. 0 for the same value everywhere, which must be four numbers of 32 bits.
    pub stride: u32,
    /// 0 for a new one with each vertex, or after how many instances there is a new one.
    pub every: u32,
}

/// Up to four numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Format {
    /// What each of them is.
    pub number: Number,
    /// 1 to 4.
    pub count: u8,
}

/// The integers become -1 to 1, or 0 to 1, but the `Whole` ones stay what they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub enum Number {
    Float,
    Half,
    I8,
    U8,
    I16,
    U16,
    /// Three of 10 bits and one of 2 in 32 bits. There are always four.
    I10,
    U10,
    WholeI8,
    WholeU8,
    WholeI16,
    WholeU16,
    WholeI32,
    WholeU32,
}

impl Format {
    /// Bytes for one vertex.
    pub fn bytes(self) -> u32 {
        let one = match self.number {
            Number::I10 | Number::U10 => return 4,
            Number::Float | Number::WholeI32 | Number::WholeU32 => 4,
            Number::I8 | Number::U8 | Number::WholeI8 | Number::WholeU8 => 1,
            Number::Half | Number::I16 | Number::U16 | Number::WholeI16 | Number::WholeU16 => 2,
        };
        one * u32::from(self.count)
    }

    /// `MTLVertexFormat`
    fn code(self) -> Option<usize> {
        let (one, two) = match self.number {
            Number::I10 => return (self.count == 4).then_some(40),
            Number::U10 => return (self.count == 4).then_some(41),
            Number::Float => (28, 29),
            Number::Half => (53, 25),
            Number::WholeU8 => (45, 1),
            Number::WholeI8 => (46, 4),
            Number::WholeU16 => (49, 13),
            Number::WholeI16 => (50, 16),
            Number::WholeI32 => (32, 33),
            Number::WholeU32 => (36, 37),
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

/// How a color is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub struct Color {
    pub pixels: Pixels,
    pub blend: Option<Blend>,
    /// Red, green, blue, alpha.
    pub mask: [bool; 4],
}

/// What a [`Pipeline`] is made for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub struct Setup {
    pub inputs: Vec<Fetch>,
    pub colors: [Option<Color>; COLORS],
    pub depth: Option<Pixels>,
    pub samples: u32,
    /// Writes vertices into buffers and draws nothing. Then there are no colors and no depth.
    pub captures: bool,
}

/// A program with the way its vertices are read and its colors are written.
pub struct Pipeline {
    object: Object,
    setup: Setup,
    needs: Rc<Needs>,
}

/// What is drawn on. All have the same size, or the smallest one counts, and the same number of samples.
#[derive(Clone, Copy, Default)]
pub struct Target<'a> {
    /// Pictures that one can draw colors on.
    pub colors: [Option<(&'a Texture, Spot)>; COLORS],
    /// One with depths.
    pub depth: Option<(&'a Texture, Spot)>,
}

impl<'a> Target<'a> {
    /// One color only.
    pub fn color(texture: &'a Texture, at: Spot) -> Target<'a> {
        Target::default().with_color(texture, at)
    }
    fn with_color(mut self, texture: &'a Texture, at: Spot) -> Target<'a> {
        self.colors[0] = Some((texture, at));
        self
    }

    /// Width, height and samples, if that is something to draw on.
    pub fn size(&self) -> Option<(u32, u32, u32)> {
        let mut all: Option<(u32, u32, u32)> = None;
        let mut bytes = 0;
        for (i, (t, at)) in self.colors.iter().flatten().chain(&self.depth).enumerate() {
            let is_depth = i == self.colors.iter().flatten().count();
            let fits = if is_depth { t.plan.pixels.has_depth() } else { t.plan.pixels.draws() };
            let [w, h, _] = t.plan.level(at.level).filter(|_| fits && t.has(*at, [0, 0, 1, 1]))?;
            bytes += if is_depth { 0 } else { t.plan.pixels.bytes() };
            all = Some(match all {
                Some((_, _, samples)) if samples != t.plan.samples => return None,
                Some((a, b, samples)) => (a.min(w), b.min(h), samples),
                None => (w, h, t.plan.samples),
            });
        }
        // No picture may be there twice.
        let list = || self.colors.iter().flatten().map(|(t, at)| (Retained::as_ptr(&t.object), *at));
        let twice = list().enumerate().any(|(i, one)| list().take(i).any(|o| o == one));
        all.filter(|_| !twice && bytes <= MOST_COLOR)
    }

    fn key(&self) -> Key {
        let address = |t: &Option<(&Texture, Spot)>| t.map(|(t, at)| (Retained::as_ptr(&t.object) as usize, at));
        (self.colors.each_ref().map(address), address(&self.depth))
    }
}

type Key = ([Option<(usize, Spot)>; COLORS], Option<(usize, Spot)>);

/// Where the numbers of an input are.
#[derive(Clone, Copy)]
pub enum Source<'a> {
    /// From this byte on, a multiple of 4.
    Buffer(&'a Buffer, usize),
    /// For all vertices: the bits of four numbers.
    Value([u32; 4]),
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
    /// Likewise, a buffer for each block, from this byte on, a multiple of 256.
    pub blocks: [&'a [(&'a Buffer, usize)]; 2],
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
    /// How often.
    pub instances: u32,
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

/// Whether anything of what was drawn was seen.
pub struct Query {
    buffer: Rc<Buffer>,
    /// Passes that it had.
    passes: usize,
    /// The last work that writes to it.
    last: u64,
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
    /// The open query and the number of visibility slots in use.
    watch: Option<(Rc<Buffer>, usize)>,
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
                watch: None,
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
        Ok(Buffer { object, len, used: Cell::new(0), written: Cell::new(0), highest: RefCell::default(), held })
    }

    /// A buffer with these bytes.
    pub fn buffer_with(&mut self, bytes: &[u8]) -> Result<Buffer, Refused> {
        let (object, held) = autoreleasepool(|_| self.memory(Ok(bytes)))?;
        Ok(Buffer { object, len: bytes.len(), used: Cell::new(0), written: Cell::new(0), highest: RefCell::default(), held })
    }

    /// Waits until the graphics processor no longer writes to a buffer, so that it has bytes.
    pub fn settle(&mut self, buffer: &Buffer) -> Result<(), Refused> {
        if !self.owns(buffer) {
            return Err(Refused::Wrong);
        }
        if buffer.written.get() <= self.progress.done() {
            return Ok(());
        }
        if buffer.written.get() > self.sent { self.finish() } else { self.wait_for(buffer.written.get()) }
    }

    /// Replaces a part of a buffer.
    pub fn write(&mut self, buffer: &mut Buffer, offset: usize, bytes: &[u8]) -> Result<(), Refused> {
        if !self.owns(buffer) || offset.checked_add(bytes.len()).is_none_or(|end| end > buffer.len) {
            return Err(Refused::Wrong);
        }
        if bytes.is_empty() {
            return Ok(());
        }
        self.settle(buffer)?;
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

    /// A picture with 8 bits for each of red, green, blue and alpha.
    pub fn texture(&mut self, form: Form, width: u32, height: u32, levels: u32) -> Result<Texture, Refused> {
        self.make(&Plan { form, levels, ..Plan::flat(Pixels::Rgba8, width, height) })
    }

    /// A picture with zeros in all of its levels, and with a depth of 1 if it is for depth.
    pub fn make(&mut self, plan: &Plan) -> Result<Texture, Refused> {
        let bytes = plan.bytes().ok_or(Refused::Wrong)?;
        let held = self.hold(bytes)?;
        let draws = plan.pixels.draws() || plan.pixels.has_depth();
        autoreleasepool(|_| {
            let descriptor = new(c"MTLTextureDescriptor").ok_or(Refused::Memory)?;
            let kind = match plan.form {
                Form::Flat if plan.samples > 1 => 4usize,
                Form::Flat => 2,
                Form::Cube => 5,
                Form::Layers => 3,
                Form::Solid => 7,
            };
            let (deep, layers) = if plan.form == Form::Solid { (plan.deep, 1) } else { (1, plan.deep) };
            // SAFETY: setters of the descriptor with numbers that they know, for a picture that there can be;
            // storage 2 is for the graphics processor alone; usage 1 and 4 are reading and drawing on.
            let object: Option<Object> = unsafe {
                let d = &*descriptor;
                let () = msg_send![d, setTextureType: kind];
                let () = msg_send![d, setPixelFormat: plan.pixels.code()];
                let () = msg_send![d, setWidth: plan.width as usize];
                let () = msg_send![d, setHeight: plan.height as usize];
                let () = msg_send![d, setDepth: deep as usize];
                let () = msg_send![d, setArrayLength: layers as usize];
                let () = msg_send![d, setMipmapLevelCount: plan.levels as usize];
                let () = msg_send![d, setSampleCount: plan.samples as usize];
                let () = msg_send![d, setStorageMode: 2usize];
                let () = msg_send![d, setUsage: if draws { 5usize } else { 1usize }];
                msg_send![&*self.device, newTextureWithDescriptor: d]
            };
            let texture = Texture { object: object.ok_or(Refused::Memory)?, plan: *plan, held: Rc::new(held) };
            // What was in the memory before is not for anyone to see. A pass is the fastest, but it is for one slice.
            let slices = plan.level(0).map_or(1, |s| s[2]);
            if draws && (slices <= 6 || plan.pixels.has_depth()) {
                for level in 0..plan.levels {
                    for face in 0..plan.level(level).map_or(0, |s| s[2]) {
                        let at = Some((&texture, Spot { level, face }));
                        let mut target = Target::default();
                        if plan.pixels.has_depth() {
                            target.depth = at;
                        } else {
                            target.colors[0] = at;
                        }
                        self.pass(&target, &[Some([0.0; 4]); COLORS], Some(1.0), Some(0))?;
                    }
                }
                self.end();
                return Ok(texture);
            }
            let [w, h, _] = plan.level(0).unwrap_or([1; 3]);
            let (zeros, _held) = self.memory(Err(plan.pixels.size(w, h)))?;
            for level in 0..plan.levels {
                let [w, h, deep] = plan.level(level).unwrap_or([1; 3]);
                for face in 0..deep {
                    self.put(&zeros, &texture, Spot { level, face }, [0, 0, w, h], 1)?;
                }
            }
            Ok(texture)
        })
    }

    /// Some levels of a picture, and one slice of it if that is given, which then is flat. It is the same memory.
    pub fn part(&self, texture: &Texture, levels: std::ops::Range<u32>, face: Option<u32>) -> Result<Texture, Refused> {
        let plan = texture.plan;
        let [width, height, slices] = plan.level(levels.start).ok_or(Refused::Wrong)?;
        let is_solid = plan.form == Form::Solid;
        if levels.end > plan.levels || levels.is_empty() || plan.samples != 1 || face.is_some_and(|f| f >= slices || is_solid) {
            return Err(Refused::Wrong);
        }
        let form = if face.is_some() { Form::Flat } else { plan.form };
        let deep = match form {
            Form::Layers | Form::Solid => slices,
            _ => 1,
        };
        let kind = match form {
            Form::Flat => 2usize,
            Form::Cube => 5,
            Form::Layers => 3,
            Form::Solid => 7,
        };
        let (at, len) = match face {
            Some(face) => (face as usize, 1),
            None if is_solid => (0, 1),
            None => (0, slices as usize),
        };
        // SAFETY: the picture has these levels and slices, and the kind fits what it is.
        let object: Option<Object> = autoreleasepool(|_| unsafe {
            msg_send![
                &*texture.object,
                newTextureViewWithPixelFormat: plan.pixels.code(),
                textureType: kind,
                levels: Range { at: levels.start as usize, len: levels.len() },
                slices: Range { at, len }
            ]
        });
        let plan = Plan { form, width, height, deep, levels: levels.end - levels.start, ..plan };
        Ok(Texture { object: object.ok_or(Refused::Memory)?, plan, held: texture.held.clone() })
    }

    /// Replaces an area (x, y, width, height) of so many slices, line by line, from the bytes of its pixels.
    pub fn upload(&mut self, texture: &Texture, at: Spot, area: [u32; 4], deep: u32, pixels: &[u8]) -> Result<(), Refused> {
        let plan = texture.plan;
        let fits = texture.has_all(at, area, deep) && texture.has_blocks(at, area) && plan.samples == 1 && !plan.pixels.has_stencil();
        if !fits || pixels.len() != plan.pixels.size(area[2], area[3]).saturating_mul(deep as usize) {
            return Err(Refused::Wrong);
        }
        autoreleasepool(|_| {
            let (from, _held) = self.memory(Ok(pixels))?;
            self.put(&from, texture, at, area, deep)
        })
    }

    /// Copies from memory that has all the bytes of the area, which was checked.
    fn put(&mut self, from: &AnyObject, texture: &Texture, at: Spot, area: [u32; 4], deep: u32) -> Result<(), Refused> {
        let [x, y, w, h] = area.map(|v| v as usize);
        let (line, lines) = texture.plan.pixels.lines(area[2], area[3]);
        let is_solid = texture.plan.form == Form::Solid;
        let (times, thick) = if is_solid { (1, deep as usize) } else { (deep, 1) };
        for i in 0..times {
            let encoder = self.copies((w * h).saturating_mul(thick))?;
            let (slice, z) = texture.slice(Spot { face: at.face + i, ..at });
            // SAFETY: the area is in the level and the buffer has all of its bytes, as was checked. The
            // commands keep both.
            unsafe {
                let () = msg_send![
                    &*encoder,
                    copyFromBuffer: from,
                    sourceOffset: line * lines * i as usize,
                    sourceBytesPerRow: line,
                    sourceBytesPerImage: line * lines,
                    sourceSize: Three { x: w, y: h, z: thick },
                    toTexture: &*texture.object,
                    destinationSlice: slice,
                    destinationLevel: at.level as usize,
                    destinationOrigin: Three { x, y, z }
                ];
            }
        }
        Ok(())
    }

    /// Copies an area to a place in another picture with the same pixels, or in another slice or level of the same one.
    pub fn copy(&mut self, from: &Texture, at: Spot, area: [u32; 4], to: &Texture, there: Spot, place: [u32; 2]) -> Result<(), Refused> {
        let goal = [place[0], place[1], area[2], area[3]];
        let same = from.plan.pixels == to.plan.pixels && from.plan.samples == to.plan.samples;
        let twice = Retained::as_ptr(&from.object) == Retained::as_ptr(&to.object) && at == there;
        let blocks = from.has_blocks(at, area) && to.has_blocks(there, goal);
        // Those with more samples or with depths can only be copied as a whole.
        let whole = |t: &Texture, at: Spot, a: [u32; 4]| t.plan.level(at.level).is_some_and(|s| a == [0, 0, s[0], s[1]]);
        let parts = from.plan.samples == 1 && !from.plan.pixels.has_depth() || whole(from, at, area) && whole(to, there, goal);
        if !same || twice || !blocks || !parts || !from.has(at, area) || !to.has(there, goal) {
            return Err(Refused::Wrong);
        }
        autoreleasepool(|_| {
            let [x, y, w, h] = area.map(|v| v as usize);
            let encoder = self.copies(w * h)?;
            let ((slice, z), (slice_there, z_there)) = (from.slice(at), to.slice(there));
            // SAFETY: both areas are in their levels, have the same pixels and are not the same.
            unsafe {
                let () = msg_send![
                    &*encoder,
                    copyFromTexture: &*from.object,
                    sourceSlice: slice,
                    sourceLevel: at.level as usize,
                    sourceOrigin: Three { x, y, z },
                    sourceSize: Three { x: w, y: h, z: 1 },
                    toTexture: &*to.object,
                    destinationSlice: slice_there,
                    destinationLevel: there.level as usize,
                    destinationOrigin: Three { x: place[0] as usize, y: place[1] as usize, z: z_there }
                ];
            }
            Ok(())
        })
    }

    /// Whether floats of 32 bits can be read smoothly.
    pub fn smooths_floats(&self) -> bool {
        // SAFETY: a property of every device.
        unsafe { msg_send![&*self.device, supports32BitFloatFiltering] }
    }

    /// Whether this device accepts BC compressed textures (including S3TC).
    pub fn supports_bc(&self) -> bool {
        // SAFETY: a device property since macOS 11, the first on Apple silicon.
        unsafe { msg_send![&*self.device, supportsBCTextureCompression] }
    }

    /// Makes the smaller levels from the largest.
    pub fn shrink(&mut self, texture: &Texture) -> Result<(), Refused> {
        let pixels = texture.plan.pixels;
        if !pixels.draws() || !pixels.smooths(self.smooths_floats()) || texture.plan.samples != 1 {
            return Err(Refused::Wrong);
        }
        if texture.plan.levels == 1 {
            return Ok(());
        }
        autoreleasepool(|_| {
            // Each level is a pass of its own.
            let [w, h, slices] = texture.plan.level(0).unwrap_or([1; 3]).map(|v| v as usize);
            self.step(ENCODER.saturating_mul(slices.min(64)) * texture.plan.levels as usize, 0)?;
            let encoder = self.copies((w * h).saturating_mul(slices))?;
            // SAFETY: the picture has more than one level and a format that can be drawn on and smoothed.
            let () = unsafe { msg_send![&*encoder, generateMipmapsForTexture: &*texture.object] };
            Ok(())
        })
    }

    /// Makes one sample of the many that each pixel of `from` has. Both have the same size and pixels, which are no whole numbers.
    pub fn resolve(&mut self, from: &Texture, to: &Texture, there: Spot) -> Result<(), Refused> {
        let (a, b) = (from.plan, to.plan);
        let size = b.level(there.level).ok_or(Refused::Wrong)?;
        let fits = a.samples > 1 && b.samples == 1 && a.pixels == b.pixels && a.pixels.base() == Base::Float;
        if !fits || [a.width, a.height] != size[..2] || !to.has(there, [0, 0, 1, 1]) {
            return Err(Refused::Wrong);
        }
        let mut target = Target::default();
        if a.pixels.has_depth() {
            target.depth = Some((from, Spot::default()));
        } else {
            target.colors[0] = Some((from, Spot::default()));
        }
        autoreleasepool(|_| {
            self.pass_to(&target, &[None; COLORS], None, None, Some((to, there)))?;
            self.end();
            Ok(())
        })
    }

    /// Reads an area (x, y, width, height), line by line, as the bytes of its pixels, and waits for it.
    pub fn read(&mut self, texture: &Texture, at: Spot, area: [u32; 4]) -> Result<Vec<u8>, Refused> {
        let [x, y, w, h] = area.map(|v| v as usize);
        let pixels = texture.plan.pixels;
        if pixels.has_depth() || pixels.is_packed() || texture.plan.samples != 1 || !texture.has(at, area) {
            return Err(Refused::Wrong);
        }
        let len = pixels.size(area[2], area[3]);
        let (slice, z) = texture.slice(at);
        autoreleasepool(|_| {
            let (to, _held) = self.memory(Err(len))?;
            let encoder = self.copies(w * h)?;
            // SAFETY: the area is in the level, and the buffer has room for all of it.
            unsafe {
                let () = msg_send![
                    &*encoder,
                    copyFromTexture: &*texture.object,
                    sourceSlice: slice,
                    sourceLevel: at.level as usize,
                    sourceOrigin: Three { x, y, z },
                    sourceSize: Three { x: w, y: h, z: 1 },
                    toBuffer: &*to,
                    destinationOffset: 0usize,
                    destinationBytesPerRow: len / h,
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
        let Plan { form, pixels, samples, width, height, .. } = texture.plan;
        let (w, h) = (width as usize, height as usize);
        if form != Form::Flat || pixels != Pixels::Rgba8 || samples != 1 || to.memory.as_ref().is_none_or(|m| m.len < w * h * 4) {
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

    /// Something that reads pictures.
    pub fn sampler(&mut self, how: &Reading) -> Result<Sampler, Refused> {
        let known = |v: &u8| matches!(v, 0 | 2 | 3);
        let levels = how.levels.map(f32::from_bits);
        let fits = how.shrunk <= 1 && how.grown <= 1 && how.between <= 2 && how.wrap.iter().all(known) && how.compare.is_none_or(|c| c <= 7);
        if !fits || !(1..=16).contains(&how.tilt) || !levels.iter().all(|l| (0.0..=1000.0).contains(l)) || levels[0] > levels[1] {
            return Err(Refused::Wrong);
        }
        autoreleasepool(|_| {
            let descriptor = new(c"MTLSamplerDescriptor").ok_or(Refused::Memory)?;
            // SAFETY: setters of the descriptor with numbers that they know.
            let object: Option<Object> = unsafe {
                let d = &*descriptor;
                let () = msg_send![d, setMinFilter: usize::from(how.shrunk)];
                let () = msg_send![d, setMagFilter: usize::from(how.grown)];
                let () = msg_send![d, setMipFilter: usize::from(how.between)];
                let () = msg_send![d, setSAddressMode: usize::from(how.wrap[0])];
                let () = msg_send![d, setTAddressMode: usize::from(how.wrap[1])];
                let () = msg_send![d, setRAddressMode: usize::from(how.wrap[2])];
                let () = msg_send![d, setLodMinClamp: levels[0]];
                let () = msg_send![d, setLodMaxClamp: levels[1]];
                let () = msg_send![d, setMaxAnisotropy: usize::from(how.tilt)];
                if let Some(compare) = how.compare {
                    let () = msg_send![d, setCompareFunction: usize::from(compare)];
                }
                msg_send![&*self.device, newSamplerStateWithDescriptor: d]
            };
            object.map(Sampler).ok_or(Refused::Memory)
        })
    }

    // ----- programs -----

    /// Compiles a program, on another thread. The error is for `getProgramInfoLog`.
    pub fn program(&mut self, linked: &Linked) -> Result<Program, String> {
        let mut blocks = [Vec::new(), Vec::new()];
        for group in linked.groups() {
            for (list, at) in blocks.iter_mut().zip(group.at) {
                if let Some(at) = at.map(|at| at as usize) {
                    list.resize(list.len().max(at + 1), 0);
                    list[at] = group.size;
                }
            }
        }
        let (registers, samplers, work) = (linked.registers(), linked.samplers().clone(), linked.work());
        let strides = linked.strides().to_vec();
        if registers.iter().any(|r| *r == 0 || *r > 4096) || samplers.iter().any(|c| c.len() > 16) || blocks.iter().any(|b| b.len() > 12) {
            return Err("the program is too large".into());
        }
        let (device, source) = (self.device.clone(), linked.source().to_owned());
        // SAFETY: a device and the functions of a library may be used on any thread, one after the other or at
        // the same time.
        let captures = !strides.is_empty();
        // SAFETY: as above.
        let (vertex, fragment, capture) = unsafe { self.apart(move || functions(&device, &source, captures)) }?;
        let needs = Rc::new(Needs { registers, samplers, blocks, strides, work });
        Ok(Program { vertex, fragment, capture, outputs: linked.outputs().to_vec(), needs })
    }

    /// Makes a program ready for drawing, on another thread.
    pub fn pipeline(&mut self, program: &Program, setup: &Setup) -> Result<Pipeline, String> {
        let wrong = || "the vertices cannot be read in this way".to_owned();
        let mut seen = [false; 16];
        for f in &setup.inputs {
            let place = seen.get_mut(f.location as usize).ok_or_else(wrong)?;
            let wide = matches!(f.format.number, Number::Float | Number::WholeI32 | Number::WholeU32) && f.format.count == 4;
            let constant = f.stride == 0 && wide && f.every == 0;
            let stepped = f.stride % 4 == 0 && f.stride <= 2048 && f.stride >= f.format.bytes();
            if std::mem::replace(place, true) || f.format.code().is_none() || !(constant || stepped) {
                return Err(wrong());
            }
        }
        let mut own = setup.clone();
        for (i, color) in own.colors.iter_mut().enumerate() {
            let Some(color) = color else { continue };
            let known = |b: Blend| b.color[0] <= 4 && b.alpha[0] <= 4 && !b.color[1..].iter().chain(&b.alpha[1..]).any(|f| *f > 14);
            if color.blend.is_some_and(|b| !known(b)) || !color.pixels.draws() {
                return Err(wrong());
            }
            match program.outputs.get(i).copied().flatten() {
                Some(base) if base != color.pixels.base() => return Err("the program writes another kind of number than the picture has".into()),
                Some(_) => {}
                // What the program does not write has no value.
                None => color.mask = [false; 4],
            }
            if !color.pixels.mixes() {
                color.blend = None;
            }
        }
        let fits = setup.depth.is_none_or(Pixels::has_depth) && matches!(setup.samples, 1 | 2 | 4);
        if !fits || setup.captures && (setup.depth.is_some() || setup.colors.iter().any(Option::is_some)) {
            return Err(wrong());
        }
        let vertex = if setup.captures { program.capture.clone().ok_or_else(wrong)? } else { program.vertex.clone() };
        let (device, fragment) = (self.device.clone(), program.fragment.clone());
        // SAFETY: a device, functions and pipelines may be used on any thread, also at the same time.
        let object = unsafe { self.apart(move || pipeline(&device, &vertex, &fragment, &own)) }?;
        Ok(Pipeline { object, setup: setup.clone(), needs: program.needs.clone() })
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
    fn pass(&mut self, target: &Target, colors: &[Option<[f64; 4]>; COLORS], depth: Option<f64>, stencil: Option<u32>) -> Result<Object, Refused> {
        self.pass_to(target, colors, depth, stencil, None)
    }

    /// The same. With `into`, the only picture of the target is written there with one sample at the end.
    fn pass_to(
        &mut self,
        target: &Target,
        clears: &[Option<[f64; 4]>; COLORS],
        depth: Option<f64>,
        stencil: Option<u32>,
        into: Option<(&Texture, Spot)>,
    ) -> Result<Object, Refused> {
        let (width, height, samples) = target.size().ok_or(Refused::Wrong)?;
        let drawn = target.colors.iter().flatten().count().max(1) as u64;
        let visible = into.is_none() && depth.is_none() && stencil.is_none() && clears.iter().all(Option::is_none);
        if visible && self.watch.as_ref().is_some_and(|w| w.1 == PLACES) {
            self.finish()?;
            if let Some((buffer, passes)) = &mut self.watch {
                // A positive result is final. Otherwise every slot is zero and can be reused.
                *passes = if buffer.bytes().iter().any(|b| *b != 0) { PLACES + 1 } else { 0 };
            }
        }
        self.step(ENCODER, u64::from(width) * u64::from(height) * u64::from(samples) * drawn)?;
        self.end();
        let commands = self.commands()?;
        let class = class(c"MTLRenderPassDescriptor").ok_or(Refused::Memory)?;
        let action = |clears: bool| if clears { 2usize } else { 1usize };
        // SAFETY: setters of the descriptor with pictures that can be drawn on, levels and slices that they have,
        // and numbers that they know: 1 is to load and to store, 2 to clear, 3 to store both. The commands keep the pictures.
        let encoder: Option<Object> = unsafe {
            let d: Object = msg_send![class, renderPassDescriptor];
            let place = |a: &AnyObject, (texture, spot): (&Texture, Spot)| {
                let (slice, plane) = texture.slice(spot);
                let () = msg_send![a, setTexture: &*texture.object];
                let () = msg_send![a, setLevel: spot.level as usize];
                let () = msg_send![a, setSlice: slice];
                let () = msg_send![a, setDepthPlane: plane];
                let () = msg_send![a, setStoreAction: 1usize];
                if let Some((texture, spot)) = into {
                    let (slice, plane) = texture.slice(spot);
                    let () = msg_send![a, setResolveTexture: &*texture.object];
                    let () = msg_send![a, setResolveLevel: spot.level as usize];
                    let () = msg_send![a, setResolveSlice: slice];
                    let () = msg_send![a, setResolveDepthPlane: plane];
                    let () = msg_send![a, setStoreAction: 3usize];
                }
            };
            let colors: Object = msg_send![&*d, colorAttachments];
            for (i, (color, clear)) in target.colors.iter().zip(clears).enumerate() {
                let Some(color) = color else { continue };
                let a = at(&colors, i).ok_or(Refused::Memory)?;
                place(&a, *color);
                let () = msg_send![&*a, setLoadAction: action(clear.is_some())];
                let [r, g, b, alpha] = clear.unwrap_or_default();
                let () = msg_send![&*a, setClearColor: Color4 { r, g, b, a: alpha }];
            }
            if let Some(picture) = target.depth {
                let a: Object = msg_send![&*d, depthAttachment];
                place(&a, picture);
                let () = msg_send![&*a, setLoadAction: action(depth.is_some())];
                let () = msg_send![&*a, setClearDepth: depth.unwrap_or(1.0).clamp(0.0, 1.0)];
                if picture.0.plan.pixels.has_stencil() {
                    let a: Object = msg_send![&*d, stencilAttachment];
                    place(&a, picture);
                    let () = msg_send![&*a, setLoadAction: action(stencil.is_some())];
                    let () = msg_send![&*a, setClearStencil: stencil.unwrap_or(0) & 0xff];
                }
            }
            if let Some((buffer, passes)) = self.watch.as_mut().filter(|w| visible && w.1 < PLACES) {
                let () = msg_send![&*d, setVisibilityResultBuffer: &*buffer.object];
                *passes += 1;
            }
            msg_send![&*commands, renderCommandEncoderWithDescriptor: &*d]
        };
        let encoder = encoder.ok_or(Refused::Memory)?;
        self.encoder = Some(Encoder::Draw(encoder.clone(), target.key()));
        if let Some((_, passes)) = self.watch.as_ref().filter(|w| visible && w.1 <= PLACES) {
            // SAFETY: the pass has the buffer, which has 8 bytes at each place. 1 is to say only whether.
            let () = unsafe { msg_send![&*encoder, setVisibilityResultMode: 1usize, offset: (passes - 1) * 8] };
        }
        Ok(encoder)
    }

    /// Something that finds out whether anything is seen.
    pub fn query(&mut self) -> Result<Query, Refused> {
        Ok(Query { buffer: Rc::new(self.buffer(PLACES * 8)?), passes: 0, last: 0 })
    }

    /// Looks at what is drawn from now on. The query must not have been used before, and there is one at a time.
    pub fn begin(&mut self, query: &Query) -> Result<(), Refused> {
        if self.watch.is_some() || query.last != 0 || query.passes != 0 || !self.owns(&query.buffer) {
            return Err(Refused::Wrong);
        }
        self.end();
        self.watch = Some((query.buffer.clone(), 0));
        Ok(())
    }

    /// Ends what [`begin`](Self::begin) has begun with the same query.
    pub fn stop(&mut self, query: &mut Query) {
        let Some((buffer, passes)) = self.watch.take() else { return };
        self.end();
        if Rc::ptr_eq(&buffer, &query.buffer) {
            let last = self.mark();
            (query.passes, query.last) = (passes, last);
            query.buffer.used.set(last);
            query.buffer.written.set(last);
        }
    }

    /// What a query found, if its work is done.
    pub fn answer(&self, query: &Query) -> Option<bool> {
        let is_done = self.owns(&query.buffer) && query.last <= self.progress.done();
        if self.watch.as_ref().is_some_and(|w| Rc::ptr_eq(&w.0, &query.buffer)) { return None; }
        is_done.then(|| query.buffer.bytes().iter().any(|b| *b != 0))
    }

    /// The number of the work that has all that was asked for so far, for [`is_done`](Self::is_done).
    pub fn mark(&self) -> u64 {
        self.sent + u64::from(self.commands.is_some())
    }

    /// Whether the work with this number is done.
    pub fn is_done(&self, number: u64) -> bool {
        self.progress.done() >= number
    }

    /// Fills all of a target: with colors, a depth from 0 to 1, a stencil value.
    pub fn clear(&mut self, target: &Target, colors: &[Option<[f64; 4]>; COLORS], depth: Option<f64>, stencil: Option<u32>) -> Result<(), Refused> {
        if colors.iter().flatten().flatten().chain(&depth).any(|v| !v.is_finite()) {
            return Err(Refused::Wrong);
        }
        autoreleasepool(|_| {
            self.pass(target, colors, depth, stencil)?;
            // A subsequent draw needs a pass with its own visibility slot.
            if self.watch.is_some() { self.end(); }
            Ok(())
        })
    }

    /// The work of a draw on an area of so many pixels, as far as it can be known before, or an error if it is
    /// too much. What it cannot know is how often each pixel is drawn.
    fn judge(&mut self, d: &Draw, pixels: u64) -> Result<u64, Refused> {
        let count = match d.vertices {
            Vertices::Row { count, .. } | Vertices::Listed { count, .. } => count,
        };
        let all = u64::from(count).saturating_mul(d.instances.into());
        let own = d.pipeline.needs.work;
        let vertices = own[0].max(16).saturating_mul(all);
        let work = vertices.saturating_add(own[1].max(1).saturating_mul(pixels));
        if all > MOST_INSTANCED {
            return Err(Refused::Memory);
        }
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
        self.run(d, None)
    }

    /// Draws an internal clear or copy outside the current visibility query.
    pub fn draw_internal(&mut self, d: &Draw) -> Result<(), Refused> {
        let Some(watch) = self.watch.take() else { return self.draw(d) };
        self.end();
        let result = self.draw(d);
        self.end();
        self.watch = Some(watch);
        result
    }

    /// Writes what the vertices make into the buffer `to`, from byte `at` on, a multiple of 4, and at most `len` bytes. It is
    /// the one with the number `which` of those that the program writes. The pipeline is one that captures, and there is no target.
    pub fn capture(&mut self, d: &Draw, which: u32, to: &mut Buffer, at: usize, len: usize) -> Result<(), Refused> {
        let fits = at % 4 == 0 && at.checked_add(len).is_some_and(|end| end <= to.len) && self.owns(to);
        if !fits || d.pipeline.needs.strides.len() <= which as usize {
            return Err(Refused::Wrong);
        }
        self.run(d, Some((which, to, at, len)))
    }

    fn run(&mut self, d: &Draw, capture: Option<(u32, &mut Buffer, usize, usize)>) -> Result<(), Refused> {
        let (setup, needs) = (&d.pipeline.setup, &d.pipeline.needs);
        let is_empty = d.target.colors.iter().all(Option::is_none) && d.target.depth.is_none();
        let (width, height, samples) = if capture.is_some() && is_empty { (1, 1, 1) } else { d.target.size().ok_or(Refused::Wrong)? };
        let pixels = |t: &Option<(&Texture, Spot)>| t.map(|t| t.0.plan.pixels);
        let colors = setup.colors.iter().zip(&d.target.colors).all(|(a, b)| a.map(|c| c.pixels) == pixels(b));
        let fits = colors && setup.depth == pixels(&d.target.depth) && setup.samples == samples && setup.inputs.len() == d.sources.len();
        if !fits || d.cull > 2 || setup.captures != capture.is_some() {
            return Err(Refused::Wrong);
        }
        if d.instances == 0 {
            return Ok(());
        }
        for stage in 0..2 {
            let (own, samplers) = (d.textures[stage], &needs.samplers[stage]);
            let kinds = own.len() == samplers.len() && own.iter().zip(samplers).all(|(t, s)| t.0.fits(*s));
            let (blocks, sizes) = (d.blocks[stage], &needs.blocks[stage]);
            let reaches = |(b, at): &(&Buffer, usize), size: &u32| at % 256 == 0 && at.saturating_add(*size as usize) <= b.len;
            let blocks = blocks.len() == sizes.len() && blocks.iter().zip(sizes).all(|(b, size)| self.owns(b.0) && reaches(b, size));
            if !kinds || !blocks || d.constants[stage].len() != needs.registers[stage] as usize * 4 {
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
                self.settle(buffer)?;
                // Only strips are cut at the last number.
                let cuts = matches!(d.shape, Shape::LineStrip | Shape::TriangleStrip);
                buffer.highest(offset, count as usize, wide, cuts).ok_or(Refused::Wrong)?
            }
        };
        for (fetch, source) in setup.inputs.iter().zip(d.sources) {
            let ok = match source {
                Source::Value(_) => fetch.stride == 0,
                Source::Buffer(buffer, offset) => {
                    let last = if fetch.every > 0 { (d.instances - 1) / fetch.every } else { last };
                    let end = u64::from(last) * u64::from(fetch.stride) + u64::from(fetch.format.bytes()) + (*offset).min(MOST) as u64;
                    self.owns(buffer) && fetch.stride != 0 && offset % 4 == 0 && *offset <= buffer.len && end <= buffer.len as u64
                }
            };
            if !ok {
                return Err(Refused::Wrong);
            }
        }
        // What is cut off is not drawn; Metal wants the rest to be in the target.
        let [x, y, w, h] = if capture.is_some() { [0, 0, 1, 1] } else { d.scissor };
        let (right, bottom) = (x.saturating_add(w).min(width), y.saturating_add(h).min(height));
        if right <= x || bottom <= y {
            return Ok(());
        }
        let viewport = if capture.is_some() { [0.0, 0.0, 1.0, 1.0, 0.0, 1.0] } else { d.viewport };
        let [vx, vy, vw, vh, near, far] = viewport;
        let sane = viewport.iter().all(|v| v.is_finite() && v.abs() <= 32768.0) && d.bias.iter().chain(&d.blend_color).all(|v| v.is_finite());
        if !sane || !(0.0..=1.0).contains(&near) || !(0.0..=1.0).contains(&far) {
            return Err(Refused::Wrong);
        }
        if vw <= 0.0 || vh <= 0.0 {
            return Ok(());
        }
        let work = self.judge(d, u64::from(right - x) * u64::from(bottom - y) * u64::from(samples))?;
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
                Some(Encoder::Draw(encoder, key)) if *key == d.target.key() && capture.is_none() => Some(encoder.clone()),
                _ => None,
            };
            let encoder = match open {
                Some(encoder) => encoder,
                None if capture.is_some() => self.empty_pass()?,
                None => self.pass(&d.target, &[None; COLORS], None, None)?,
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
                    let own = if stage == 0 { Stage::Vertex } else { Stage::Fragment };
                    for (i, (buffer, offset)) in d.blocks[stage].iter().enumerate() {
                        buffer.used.set(now);
                        let place = block_slot(own, i as u32) as usize;
                        if stage == 0 {
                            let () = msg_send![e, setVertexBuffer: &*buffer.object, offset: *offset, atIndex: place];
                        } else {
                            let () = msg_send![e, setFragmentBuffer: &*buffer.object, offset: *offset, atIndex: place];
                        }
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
                if let Some((which, to, at, len)) = &capture {
                    let (first, count) = match d.vertices {
                        Vertices::Row { first, count } => (first, count),
                        Vertices::Listed { count, .. } => (0, count),
                    };
                    // The program writes nothing after the last of these.
                    let what: [u32; 4] = [first, count, *which, u32::try_from(len / 4).unwrap_or(0)];
                    let [how, place] = CAPTURE_SLOTS.map(|s| s as usize);
                    let () = msg_send![e, setVertexBytes: what.as_ptr().cast::<c_void>(), length: 16usize, atIndex: how];
                    let () = msg_send![e, setVertexBuffer: &*to.object, offset: *at, atIndex: place];
                    to.used.set(now);
                    to.written.set(now);
                    to.highest.borrow_mut().clear();
                }
                let (shape, instances) = (d.shape as usize, d.instances as usize);
                match d.vertices {
                    Vertices::Row { first, count } => {
                        let () =
                            msg_send![e, drawPrimitives: shape, vertexStart: first as usize, vertexCount: count as usize, instanceCount: instances];
                    }
                    Vertices::Listed { buffer, offset, count, wide } => {
                        buffer.used.set(now);
                        let () = msg_send![
                            e,
                            drawIndexedPrimitives: shape,
                            indexCount: count as usize,
                            indexType: usize::from(wide),
                            indexBuffer: &*buffer.object,
                            indexBufferOffset: offset,
                            instanceCount: instances
                        ];
                    }
                }
            }
            if capture.is_some() {
                // What comes next may read it.
                self.end();
            }
            Ok(())
        })
    }

    /// A pass that draws on nothing.
    fn empty_pass(&mut self) -> Result<Object, Refused> {
        self.step(ENCODER, 1)?;
        self.end();
        let commands = self.commands()?;
        let class = class(c"MTLRenderPassDescriptor").ok_or(Refused::Memory)?;
        // SAFETY: a pass without pictures needs a size and a number of samples.
        let encoder: Option<Object> = unsafe {
            let d: Object = msg_send![class, renderPassDescriptor];
            let () = msg_send![&*d, setRenderTargetWidth: 1usize];
            let () = msg_send![&*d, setRenderTargetHeight: 1usize];
            let () = msg_send![&*d, setDefaultRasterSampleCount: 1usize];
            msg_send![&*commands, renderCommandEncoderWithDescriptor: &*d]
        };
        let encoder = encoder.ok_or(Refused::Memory)?;
        self.encoder = Some(Encoder::Draw(encoder.clone(), Target::default().key()));
        Ok(encoder)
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

/// The functions `vs` and `fs` of a text, and `tf` if it captures.
fn functions(device: &AnyObject, source: &str, captures: bool) -> Result<(Object, Object, Option<Object>), String> {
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
    Ok((function("vs")?, function("fs")?, if captures { Some(function("tf")?) } else { None }))
}

/// A pipeline for a setup that was checked.
fn pipeline(device: &AnyObject, vertex: &AnyObject, fragment: &AnyObject, setup: &Setup) -> Result<Object, String> {
    let wrong = || "the vertices cannot be read in this way".to_owned();
    let none = || "there is no memory".to_owned();
    let d = new(c"MTLRenderPipelineDescriptor").ok_or_else(none)?;
    let mut error: *mut AnyObject = ptr::null_mut();
    // SAFETY: setters of descriptors with numbers that were checked: formats, steps (0 for the same
    // everywhere, 1 for each vertex, 2 for instances), factors and operations. There are 31 places for
    // attributes and buffers, and at most 8 + 16 are in use.
    let object: Option<Object> = unsafe {
        let () = msg_send![&*d, setVertexFunction: vertex];
        if setup.captures {
            let () = msg_send![&*d, setRasterizationEnabled: false];
        } else {
            let () = msg_send![&*d, setFragmentFunction: fragment];
        }
        let () = msg_send![&*d, setRasterSampleCount: setup.samples as usize];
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
                let (step, rate) = match (f.stride, f.every) {
                    (0, _) => (0usize, 0usize),
                    (_, 0) => (1, 1),
                    (_, n) => (2, n as usize),
                };
                let () = msg_send![&*layout, setStepFunction: step];
                let () = msg_send![&*layout, setStepRate: rate];
            }
            let () = msg_send![&*d, setVertexDescriptor: &*vertices];
        }
        let colors: Object = msg_send![&*d, colorAttachments];
        for (i, one) in setup.colors.iter().enumerate() {
            let Some(one) = one else { continue };
            let color = at(&colors, i).ok_or_else(none)?;
            let () = msg_send![&*color, setPixelFormat: one.pixels.code()];
            let mask = one.mask.iter().fold(0usize, |m, on| m << 1 | usize::from(*on));
            let () = msg_send![&*color, setWriteMask: mask];
            if let Some(b) = one.blend {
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
        if let Some(pixels) = setup.depth {
            let () = msg_send![&*d, setDepthAttachmentPixelFormat: pixels.code()];
            if pixels.has_stencil() {
                let () = msg_send![&*d, setStencilAttachmentPixelFormat: pixels.code()];
            }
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
mod drawing;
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
    fn advertised_bc_formats_can_be_allocated() {
        let Some(mut gpu) = gpu(&Trouble::default()) else { return };
        if gpu.supports_bc() {
            for pixels in [Pixels::Bc1, Pixels::Bc1Srgb, Pixels::Bc4, Pixels::Bc7] {
                assert!(gpu.make(&Plan::flat(pixels, 4, 4)).is_ok());
            }
        }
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
        let texture = gpu.texture(Form::Flat, 1, 1, 1).unwrap();
        let target = Target::color(&texture, Spot::default());
        for _ in 0..STEPS {
            gpu.clear(&target, &[Some([0.0; 4]); COLORS], None, None).unwrap();
        }
        assert!(gpu.sent >= ENCODER as u64 - 1, "clears: {}", gpu.sent);
        let before = gpu.sent;
        for _ in 0..STEPS {
            gpu.upload(&texture, Spot::default(), [0, 0, 1, 1], 1, &[1; 4]).unwrap();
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
            let texture = gpu.texture(Form::Flat, 8192, 4096, 1).unwrap();
            assert!(gpu.bytes() <= MOST);
            drop(texture);
        }
        let _one = gpu.texture(Form::Flat, 8192, 8192, 1).unwrap();
        let _two = gpu.texture(Form::Flat, 8192, 8192, 1).unwrap();
        assert_eq!(gpu.texture(Form::Flat, 8192, 8192, 1).err(), Some(Refused::Memory));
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
    pub(super) static SLOTS: Mutex<()> = Mutex::new(());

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
        let texture = two.texture(Form::Flat, 4, 4, 1).unwrap();
        two.clear(&Target::color(&texture, Spot::default()), &[Some([0.0; 4]); COLORS], None, None).unwrap();
        let sent = two.sent;
        // As if work of the first one had hung.
        one.progress.ended(1, false, true);
        assert!(one.is_lost() && two.is_lost() && !other.is_lost());
        assert_eq!(two.flush(), Err(Refused::Lost));
        assert_eq!(two.sent, sent, "nothing was handed over");
        assert_eq!(two.clear(&Target::color(&texture, Spot::default()), &[None; COLORS], None, None), Err(Refused::Lost));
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
