//! Every `unsafe` operation of this crate, in small functions.

use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use lean_dom::NodeId;

use crate::state::Shared;

/// Isolate data slot holding `*const Shared`.
const SHARED_SLOT: u32 = 0;
/// Type tag for the pointers stored in wrapper objects.
const FIELD_TAG: u16 = 1;

/// Makes `shared` reachable from callbacks. The caller must keep an `Rc` to it
/// for as long as the isolate can run code; `JsRuntime` owns both and disposes
/// the isolate first.
pub(crate) fn set_shared(isolate: &mut v8::Isolate, shared: &Rc<Shared>) {
    isolate.set_data(SHARED_SLOT, Rc::as_ptr(shared) as *mut c_void);
}

/// The runtime's state, from inside a callback.
#[inline(always)]
pub(crate) fn shared<'a>(isolate: &v8::Isolate) -> &'a Shared {
    // SAFETY: `set_shared` ran before any callback was installed, and the
    // pointee outlives the isolate (see there). `Shared` is only ever accessed
    // through shared references; its cells check borrows at run time.
    unsafe { &*(isolate.get_data(SHARED_SLOT) as *const Shared) }
}

/// Stores a number in an internal field, encoded as a fake aligned pointer.
/// This avoids a V8 handle per read.
#[inline]
pub(crate) fn set_field(object: v8::Local<v8::Object>, field: i32, value: u32) {
    object.set_aligned_pointer_in_internal_field(
        field,
        std::ptr::without_provenance((value as usize) << 1),
        FIELD_TAG,
    );
}

/// Reads a field written by [`set_field`].
///
/// Callers must only pass objects made from this crate's templates: either a
/// V8 signature has checked the receiver, or [`is_wrapper`] did.
#[inline(always)]
pub(crate) fn field(object: v8::Local<v8::Object>, field: i32) -> u32 {
    // SAFETY: per the contract above the field exists and was written with
    // `set_field`. The result is never dereferenced.
    let raw = unsafe { object.get_aligned_pointer_from_internal_field(field, FIELD_TAG) };
    (raw.addr() >> 1) as u32
}

/// Whether the object has the internal layout of a node wrapper.
#[inline]
pub(crate) fn is_wrapper(object: v8::Local<v8::Object>) -> bool {
    object.internal_field_count() == 1 && object.is_api_wrapper()
}

/// The node a wrapper stands for; `None` once it was invalidated.
#[inline(always)]
pub(crate) fn wrapper_node(object: v8::Local<v8::Object>) -> Option<NodeId> {
    NodeId::from_index(field(object, 0) as usize)
}

/// An isolate that is entered for as long as the guard lives, so that several
/// runtimes can share a thread and be dropped in any order.
pub(crate) struct Entered<'a>(pub &'a mut v8::OwnedIsolate);

impl<'a> Entered<'a> {
    pub fn new(isolate: &'a mut v8::OwnedIsolate) -> Self {
        // SAFETY: we are on the isolate's thread (it is not `Send`), and
        // `drop` undoes this.
        unsafe { isolate.enter() };
        Entered(isolate)
    }
}

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        // SAFETY: matches `enter` in `new`; guards nest strictly because each
        // is a local of one runtime method.
        unsafe { self.0.exit() };
    }
}

/// Leaves an isolate that was just created (V8 hands it over entered).
pub(crate) fn leave_new(isolate: &v8::OwnedIsolate) {
    // SAFETY: called once right after creation, when it is the current one.
    unsafe { isolate.exit() };
}

/// Enters an isolate right before it is dropped, as its `Drop` exits it.
pub(crate) fn enter_for_drop(isolate: &v8::OwnedIsolate) {
    // SAFETY: on the isolate's thread; `OwnedIsolate::drop` calls `exit`.
    unsafe { isolate.enter() };
}

/// Installs the callback that turns heap exhaustion into termination instead
/// of a process abort.
pub(crate) fn watch_heap_limit(isolate: &mut v8::Isolate, shared: &Rc<Shared>) {
    isolate.add_near_heap_limit_callback(near_heap_limit, Rc::as_ptr(shared) as *mut c_void);
}

/// Puts the heap limit back after [`near_heap_limit`] raised it.
pub(crate) fn reset_heap_limit(isolate: &mut v8::Isolate, shared: &Rc<Shared>, limit: usize) {
    isolate.remove_near_heap_limit_callback(near_heap_limit, limit);
    watch_heap_limit(isolate, shared);
}

unsafe extern "C" fn near_heap_limit(data: *mut c_void, current: usize, initial: usize) -> usize {
    // SAFETY: `data` is the `Shared` passed in `watch_heap_limit`, which
    // outlives the isolate.
    let shared = unsafe { &*(data as *const Shared) };
    let most = initial.saturating_mul(4).saturating_add(64 << 20);
    // Not the heap but an array buffer hit its limit: script gets an
    // exception for that, so go on. Should the heap be full as well, the next
    // call says so.
    if shared.buffer_refused.swap(false, Ordering::Relaxed) && current < most {
        shared.limit_raised.set(Some(initial));
        return (current + (1 << 20)).min(most);
    }
    shared.out_of_memory.set(Some(initial));
    if let Some(handle) = shared.interrupt.get() {
        handle.terminate_execution();
    }
    // Room for the script to unwind. V8 asks only once before it gives up on
    // an allocation and ends the process, and the largest one possible, the
    // table of a big `Map` or array, is just over 1 GB. The script stops right
    // after it, so this is no licence to use that much for long; one that does
    // not get there within it takes the process with it.
    const LARGEST: usize = (1 << 30) + (64 << 20);
    (current + current / 4 + LARGEST).min(most + LARGEST).max(current)
}

pub(crate) unsafe extern "C" fn promise_rejected(message: v8::PromiseRejectMessage) {
    // SAFETY: V8 passes a message that is valid for the whole callback.
    v8::callback_scope!(unsafe scope, &message);
    crate::event_loop::on_promise_rejected(scope, &message);
}

/// V8 asks for the module behind an `import` while it links a graph.
#[allow(clippy::unnecessary_wraps)]
pub(crate) fn resolve_module<'s>(
    context: v8::Local<'s, v8::Context>,
    specifier: v8::Local<'s, v8::String>,
    _attributes: v8::Local<'s, v8::FixedArray>,
    referrer: v8::Local<'s, v8::Module>,
) -> Option<v8::Local<'s, v8::Module>> {
    // SAFETY: V8 passes the current context, valid for the whole callback.
    v8::callback_scope!(unsafe scope, context);
    crate::modules::on_resolve(scope, specifier, referrer)
}

/// V8 asks for the contents of `import.meta`.
pub(crate) unsafe extern "C" fn import_meta(
    context: v8::Local<v8::Context>,
    module: v8::Local<v8::Module>,
    meta: v8::Local<v8::Object>,
) {
    // SAFETY: as in `resolve_module`.
    v8::callback_scope!(unsafe scope, context);
    v8::scope!(let scope, scope);
    crate::modules::on_import_meta(scope, module, meta);
}

/// V8 asks whether a page may compile WebAssembly.
pub(crate) unsafe extern "C" fn allow_wasm(context: v8::Local<v8::Context>, _source: v8::Local<v8::String>) -> bool {
    // SAFETY: V8 passes the current context, valid for the whole callback.
    v8::callback_scope!(unsafe scope, context);
    crate::policy::allows(shared(scope), crate::ContentKind::Wasm, "")
}

/// Reads what [`ScriptMeta::to_options`] stored with a script. Scripts that
/// were compiled without it (timers, handlers, `eval`) have an empty list.
///
/// [`ScriptMeta::to_options`]: crate::policy::ScriptMeta::to_options
pub(crate) fn script_meta(scope: &mut v8::PinScope, options: v8::Local<v8::Data>) -> crate::policy::ScriptMeta {
    // SAFETY: V8 hands the import callback the host-defined options of the
    // referring script, which are always a `PrimitiveArray`: ours or its own
    // empty one.
    let options = unsafe { v8::Local::<v8::PrimitiveArray>::cast_unchecked(options) };
    if options.length() < 2 {
        return Default::default();
    }
    let nonce: v8::Local<v8::Value> = options.get(scope, 0).into();
    crate::policy::ScriptMeta {
        nonce: nonce.to_rust_string_lossy(scope),
        parser_inserted: v8::Local::<v8::Value>::from(options.get(scope, 1)).is_true(),
    }
}

/// Counts and limits the memory of array buffers, which V8's heap limit does
/// not cover.
struct BufferBudget {
    used: AtomicUsize,
    limit: usize,
    refused: Arc<AtomicBool>,
}

impl BufferBudget {
    fn allocate(&self, len: usize) -> *mut c_void {
        let before = self.used.fetch_add(len, Ordering::Relaxed);
        if before.saturating_add(len) <= self.limit {
            // Zeroed in all cases: fresh pages come zeroed from the system,
            // so large buffers cost nothing until touched.
            // SAFETY: `calloc` has no preconditions.
            let data = unsafe { calloc(len.max(1), 1) };
            if !data.is_null() {
                return data;
            }
        }
        self.used.fetch_sub(len, Ordering::Relaxed);
        self.refused.store(true, Ordering::Relaxed);
        std::ptr::null_mut()
    }
}

extern "C" {
    fn calloc(count: usize, size: usize) -> *mut c_void;
    fn free(data: *mut c_void);
}

unsafe extern "C" fn buffer_allocate(budget: &BufferBudget, len: usize) -> *mut c_void {
    budget.allocate(len)
}

unsafe extern "C" fn buffer_free(budget: &BufferBudget, data: *mut c_void, len: usize) {
    budget.used.fetch_sub(len, Ordering::Relaxed);
    // SAFETY: V8 returns what `allocate` handed out, once.
    unsafe { free(data) };
}

unsafe extern "C" fn budget_drop(budget: *const BufferBudget) {
    // SAFETY: `budget` came from `Box::into_raw` below; V8 calls this once.
    drop(unsafe { Box::from_raw(budget.cast_mut()) });
}

/// An allocator for array buffers that fails beyond `limit` bytes, which
/// script sees as a `RangeError`. Each failure sets `refused`.
pub(crate) fn limited_allocator(
    limit: usize,
    refused: Arc<AtomicBool>,
) -> v8::UniqueRef<v8::Allocator> {
    static VTABLE: v8::RustAllocatorVtable<BufferBudget> = v8::RustAllocatorVtable {
        allocate: buffer_allocate,
        allocate_uninitialized: buffer_allocate,
        free: buffer_free,
        drop: budget_drop,
        max_allocation_size: None,
    };
    let budget = Box::into_raw(Box::new(BufferBudget {
        used: AtomicUsize::new(0),
        limit,
        refused,
    }));
    // SAFETY: the functions match the handle type, `BufferBudget` is `Sync`,
    // and `budget_drop` frees it.
    unsafe { v8::new_rust_allocator(budget, &VTABLE) }
}

/// The addresses of native callbacks that a snapshot may refer to.
pub(crate) struct References(Vec<v8::ExternalReference>);

// SAFETY: the entries are addresses of functions, which are immutable and
// valid in all threads.
unsafe impl Send for References {}
// SAFETY: as above; the list is never changed after it is made.
unsafe impl Sync for References {}

impl References {
    /// Keeps the first of equal addresses, in order.
    pub fn new(all: Vec<v8::ExternalReference>) -> Self {
        let mut seen = std::collections::HashSet::new();
        References(
            all.into_iter()
                // SAFETY: all fields of the union are one pointer wide.
                .filter(|r| seen.insert(unsafe { r.pointer } as usize))
                .collect(),
        )
    }

    pub fn list(&self) -> &[v8::ExternalReference] {
        &self.0
    }
}
