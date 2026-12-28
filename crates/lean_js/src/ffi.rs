//! Every `unsafe` operation of this crate, in small functions.

use std::ffi::c_void;
use std::marker::PhantomData;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use lean_dom::NodeId;

use crate::state::{Alarm, Heap, Shared, State};

/// V8 158 exposes the call handler in Rust but only exports this flag in C++.
pub(crate) fn mark_undetectable(template: v8::Local<v8::ObjectTemplate>) {
    unsafe extern "C" {
        #[link_name = "_ZN2v814ObjectTemplate18MarkAsUndetectableEv"]
        fn mark(this: *const c_void);
    }
    // SAFETY: this non-virtual, no-argument method takes only the implicit
    // this pointer on the Itanium C++ ABI. As in v8's template bindings,
    // &*template points to the live handle slot. The template is still being
    // configured, with a call handler installed and no instances yet.
    unsafe { mark(std::ptr::from_ref(&*template).cast()) }
}

/// Isolate data slot holding `*const Shared`.
const SHARED_SLOT: u32 = 0;

/// Makes `shared` reachable from callbacks. The caller must keep an `Rc` to it
/// for as long as the isolate can run code; `JsRuntime` owns both and disposes
/// the isolate first.
pub(crate) fn set_shared(isolate: &mut v8::Isolate, shared: &Rc<Shared>) {
    isolate.set_data(SHARED_SLOT, Rc::as_ptr(shared) as *mut c_void);
}

/// The same with another document of the page. All of them are kept until the
/// isolate is gone or, by functions of `JsRuntime`, for as long as they are
/// current.
pub(crate) fn set_current(isolate: &mut v8::Isolate, shared: &Shared) {
    isolate.set_data(SHARED_SLOT, std::ptr::from_ref(shared) as *mut c_void);
}

/// The document's state, from inside a callback.
#[inline(always)]
pub(crate) fn shared<'a>(isolate: &v8::Isolate) -> &'a Shared {
    // SAFETY: `set_shared` ran before any callback was installed, and the
    // pointee outlives the isolate (see there). `Shared` is only ever accessed
    // through shared references; its cells check borrows at run time.
    unsafe { &*(isolate.get_data(SHARED_SLOT) as *const Shared) }
}

/// Stores a number below 2^30 in an internal field, as a small integer: V8
/// keeps those in the field itself, so neither storing nor reading allocates.
#[inline]
pub(crate) fn set_field(
    scope: &v8::PinScope<'_, '_, ()>,
    object: v8::Local<v8::Object>,
    field: i32,
    value: u32,
) {
    debug_assert!(value < 1 << 30);
    object.set_internal_field(
        field as usize,
        v8::Integer::new_from_unsigned(scope, value).into(),
    );
}

/// Reads a field written by [`set_field`].
///
/// Callers must only pass objects made from this crate's templates: either a
/// V8 signature has checked the receiver, or [`is_wrapper`] did.
#[inline(always)]
pub(crate) fn field(object: v8::Local<v8::Object>, field: i32) -> u32 {
    let object: *const v8::Object = &*object;
    // SAFETY: a `Local` points to a slot that holds the object's tagged
    // address; per the contract above it has the field.
    unsafe { layout::field(*object.cast::<usize>(), field) }
}

/// Whether the object is made from a template. All those are this crate's and
/// have at least one internal field.
#[inline]
pub(crate) fn is_wrapper(object: v8::Local<v8::Object>) -> bool {
    let pointer: *const v8::Object = &*object;
    // SAFETY: a `Local` points to a slot that holds the object's tagged
    // address.
    let address = unsafe { *pointer.cast::<usize>() };
    // SAFETY: as above.
    if unsafe { layout::is_api_object(address) } {
        return true;
    }
    // Forms have properties that V8 asks for, which makes them special like
    // collections. Those have more fields.
    // SAFETY: as above.
    unsafe { layout::is_special_object(address) && object.internal_field_count() == 1 }
}

/// Whether the object is a collection of nodes.
pub(crate) fn is_collection(object: v8::Local<v8::Object>) -> bool {
    let pointer: *const v8::Object = &*object;
    // SAFETY: as in `is_wrapper`.
    let special = unsafe { layout::is_special_object(*pointer.cast::<usize>()) };
    special && object.internal_field_count() == crate::collections::FIELDS
}

/// The node a wrapper stands for; `None` once it was invalidated.
#[inline(always)]
pub(crate) fn wrapper_node(object: v8::Local<v8::Object>) -> Option<NodeId> {
    NodeId::from_index(field(object, 0) as usize)
}

/// An isolate that is entered for as long as the guard lives, so that several
/// runtimes can share a thread and be dropped in any order.
pub(crate) struct Entered<'a>(pub &'a mut v8::OwnedIsolate, Option<Arc<BufferBudget>>);

impl<'a> Entered<'a> {
    pub fn new(isolate: &'a mut v8::OwnedIsolate) -> Self {
        // SAFETY: we are on the isolate's thread (it is not `Send`), and
        // `drop` undoes this.
        unsafe { isolate.enter() };
        let before = crate::stores::enter(isolate.get_slot::<Arc<BufferBudget>>().cloned());
        Entered(isolate, before)
    }
}

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        crate::stores::enter(self.1.take());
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

/// What tells an isolate from all others that are alive: its address, as
/// V8 hands it to the platform.
pub(crate) fn isolate_key(isolate: &v8::Isolate) -> usize {
    // SAFETY: only reads the pointer, which is not used as one here; the type
    // is a transparent wrapper of it.
    unsafe { std::mem::transmute::<v8::UnsafeRawIsolatePtr, usize>(isolate.as_raw_isolate_ptr()) }
}

/// Installs the callback that turns heap exhaustion into termination instead
/// of a process abort.
pub(crate) fn watch_heap_limit(isolate: &mut v8::Isolate, shared: &Rc<Shared>) {
    let heap = Rc::as_ptr(&shared.heap);
    // V8 asks the last one. The first is there while `lower_limit` works.
    isolate.add_near_heap_limit_callback(near_heap_limit_meanwhile, heap as *mut c_void);
    isolate.add_near_heap_limit_callback(near_heap_limit, heap as *mut c_void);
}

/// Installs the callback that ends a script before its machine code, mostly
/// that of regular expressions, fills the 256 MB of addresses that V8 has for
/// that. V8 asks nobody then, and ends the process.
pub(crate) fn watch_code(isolate: &mut v8::Isolate, shared: &Rc<Shared>) {
    let heap = Rc::as_ptr(&shared.heap);
    isolate.add_gc_epilogue_callback(after_gc, heap as *mut c_void, v8::GCType::kGCTypeAll);
}

/// With less machine code than this, nothing is done.
const MUCH_CODE: usize = 64 << 20;
/// What there may be when the next collection comes.
const MOST_CODE: usize = 224 << 20;

/// Whether machine code may need more addresses than [`MOST_CODE`] before V8
/// collects garbage again. That may come when the heap is half as large again
/// as after a collection, and all of what is new may be code.
fn code_may_fill(isolate: &mut v8::Isolate, limit: usize) -> bool {
    let all = isolate.get_heap_statistics();
    let code = all.total_heap_size_executable();
    if code < MUCH_CODE / 2 {
        return false;
    }
    // Large objects begin at a multiple of 256 KB each, and are of 128 KB or
    // more.
    let spaces = isolate.number_of_heap_spaces();
    let large = (0..spaces)
        .filter_map(|i| isolate.get_heap_space_statistics(i))
        .find(|space| space.space_name() == c"code_large_object_space")
        .map_or(0, |space| space.space_size());
    let used = all.used_heap_size();
    let more = (used / 2).min(limit.saturating_sub(used));
    let more = if large > code / 8 { more * 2 } else { more };
    code + large >= MUCH_CODE && code + large + more > MOST_CODE
}

unsafe extern "C" fn after_gc(
    mut isolate: v8::UnsafeRawIsolatePtr,
    kind: v8::GCType,
    _: v8::GCCallbackFlags,
    data: *mut c_void,
) {
    // SAFETY: V8 passes the isolate that runs, on its thread, and `data` is the
    // `Heap` passed in `watch_code`, which outlives the isolate.
    let (isolate, heap) = unsafe {
        (
            v8::Isolate::ref_from_raw_isolate_ptr_mut(&mut isolate),
            &*(data as *const Heap),
        )
    };
    heap.collections.set(heap.collections.get().wrapping_add(1));
    let whole = kind == v8::GCType::kGCTypeMarkSweepCompact;
    if whole && heap.out_of_memory.get().is_none() && heap.limit_raised.get().is_none() {
        if let Some(limit) = heap.limit_above.get() {
            lower_limit(isolate, heap, limit);
        }
    }
    let limit = heap.limit_raised.get().unwrap_or(isolate.get_heap_statistics().heap_size_limit());
    if heap.out_of_memory.get().is_some() || heap.code_checked.get() || !code_may_fill(isolate, limit) {
        return;
    }
    if let Some(handle) = heap.interrupt.get() {
        heap.code_checked.set(true);
        handle.request_interrupt(check_code, data);
    }
}

/// Runs in the script: ends it if a full collection does not help. That also
/// drops the regular expressions that V8 keeps in case they are needed again.
unsafe extern "C" fn check_code(mut isolate: v8::UnsafeRawIsolatePtr, data: *mut c_void) {
    // SAFETY: as in `after_gc`.
    let (isolate, heap) = unsafe {
        (
            v8::Isolate::ref_from_raw_isolate_ptr_mut(&mut isolate),
            &*(data as *const Heap),
        )
    };
    if heap.out_of_memory.get().is_none() {
        let limit = heap.limit_raised.get().unwrap_or(isolate.get_heap_statistics().heap_size_limit());
        isolate.low_memory_notification();
        if code_may_fill(isolate, limit) {
            heap.out_of_memory.set(Some(limit));
            isolate.terminate_execution();
        }
    }
    heap.code_checked.set(false);
}

/// Puts the heap limit back after [`near_heap_limit`] raised it, when the heap
/// was just cleaned up.
pub(crate) fn reset_heap_limit(isolate: &mut v8::Isolate, shared: &Rc<Shared>, limit: usize) {
    lower_limit(isolate, &shared.heap, limit);
    // One large array may well be more than a small limit.
    const MORE: usize = 512 << 20;
    let used = isolate.get_heap_statistics().used_heap_size();
    shared.heap.lost.set(used > limit.saturating_add(limit.max(MORE)));
}

/// Sets the heap limit to `limit`, or as near to it as V8 does: a quarter more
/// than what is in use. What is left to do then is done after a later
/// collection, or a page could fill the heap and empty it time and again, and
/// have a higher limit each time.
fn lower_limit(isolate: &mut v8::Isolate, heap: &Heap, limit: usize) {
    let data = std::ptr::from_ref(heap) as *mut c_void;
    // V8 lowers the limit only as it lets go of a callback. If none were left
    // for that moment, a heap that is over the new limit would end the process.
    isolate.remove_near_heap_limit_callback(near_heap_limit, limit);
    isolate.add_near_heap_limit_callback(near_heap_limit, data);
    let used = isolate.get_heap_statistics().used_heap_size();
    heap.limit_above.set((used + used / 4 > limit).then_some(limit));
}

/// Stops script before it starts if the heap is [lost](Heap::lost). Returns
/// whether it is.
pub(crate) fn stop_if_lost(isolate: &v8::Isolate, heap: &Heap) -> bool {
    let lost = heap.limit_above.get().filter(|_| heap.lost.get());
    if lost.is_some() {
        heap.out_of_memory.set(lost);
        isolate.terminate_execution();
    }
    lost.is_some()
}

/// V8 calls it on whatever thread runs into the limit, so it makes no handles and
/// touches nothing but the [`Alarm`]. That is not enough for it to be called
/// elsewhere than on the thread of the isolate: V8 opens a scope for handles
/// around it, which is that thread's. `platform` keeps other threads away.
unsafe extern "C" fn near_heap_limit(data: *mut c_void, current: usize, initial: usize) -> usize {
    // SAFETY: `data` is the `Heap` passed in `watch_heap_limit`. The `Shared`
    // it belongs to outlives the isolate and never lets go of it. Only the part
    // that may be shared between threads is borrowed.
    let heap: &Alarm = unsafe { &(*(data as *const Heap)).alarm };
    // Perhaps not the heap but an array buffer hit its limit, and script gets
    // an exception for that. The refusal may also be an old one, so the heap is
    // looked at before script goes on.
    let refused = heap.buffer_refused.swap(false, Ordering::Relaxed);
    if let Some(handle) = heap.interrupt.get() {
        if refused && heap.out_of_memory.get().is_none() {
            heap.limit_raised.set(Some(initial));
            handle.request_interrupt(after_refusal, data);
        } else {
            heap.out_of_memory.set(Some(initial));
            handle.terminate_execution();
        }
    }
    // Room for the script to unwind. V8 asks only once before it gives up on
    // an allocation and ends the process, and the largest one possible, the
    // table of a big `Map` or array, is just over 1 GB. The script stops right
    // after it, so this is no licence to use that much for long. Functions of
    // V8 that do not stop, such as `JSON.parse`, come here again; what they
    // make is bounded by the length of a string.
    const LARGEST: usize = (1 << 30) + (64 << 20);
    const MOST: usize = 16 << 30;
    (current + current / 4 + LARGEST).min(MOST).max(current)
}

/// The same while `lower_limit` has taken [`near_heap_limit`] away. V8 ends the
/// process if both are at one address, and equal functions may be merged, so they
/// have to differ in what they do: this one always gives a little more.
unsafe extern "C" fn near_heap_limit_meanwhile(data: *mut c_void, current: usize, initial: usize) -> usize {
    // SAFETY: V8 passes what it would pass to the other.
    unsafe { near_heap_limit(data, current, initial) }.max(current + 1)
}

/// Runs in the script that was refused an array buffer: puts the heap limit
/// back, or ends the script if its heap was over the limit anyway.
unsafe extern "C" fn after_refusal(mut isolate: v8::UnsafeRawIsolatePtr, data: *mut c_void) {
    // SAFETY: V8 passes the isolate that runs, on its thread, and `data` is the
    // `Heap` that `near_heap_limit` got, which outlives the isolate.
    let (isolate, heap) = unsafe {
        (
            v8::Isolate::ref_from_raw_isolate_ptr_mut(&mut isolate),
            &*(data as *const Heap),
        )
    };
    let Some(limit) = heap.limit_raised.get().filter(|_| heap.out_of_memory.get().is_none()) else {
        return;
    };
    if isolate.get_heap_statistics().used_heap_size() > limit {
        heap.out_of_memory.set(Some(limit));
        isolate.terminate_execution();
    } else {
        lower_limit(isolate, heap, limit);
    }
}

pub(crate) unsafe extern "C" fn promise_rejected(message: v8::PromiseRejectMessage) {
    // SAFETY: V8 passes a message that is valid for the whole callback.
    v8::callback_scope!(unsafe scope, &message);
    v8::scope!(let scope, scope);
    // An event about it would lead the page to an object of the world.
    if crate::frames::in_world(scope) || crate::frames::from_world(scope, message.get_promise().into()) {
        return;
    }
    crate::frames::at_home(scope, |scope| {
        crate::event_loop::on_promise_rejected(scope, &message);
    });
}

/// V8 asks for the module behind an `import` while it links a graph.
#[allow(clippy::unnecessary_wraps)]
pub(crate) fn resolve_module<'s>(
    context: v8::Local<'s, v8::Context>,
    specifier: v8::Local<'s, v8::String>,
    attributes: v8::Local<'s, v8::FixedArray>,
    referrer: v8::Local<'s, v8::Module>,
) -> Option<v8::Local<'s, v8::Module>> {
    // SAFETY: V8 passes the current context, valid for the whole callback.
    v8::callback_scope!(unsafe scope, context);
    crate::frames::at_home(scope, |scope| {
        crate::modules::on_resolve(scope, specifier, attributes, referrer)
    })
}

/// V8 evaluates a module that is a value and no script.
#[allow(clippy::unnecessary_wraps)]
pub(crate) fn evaluate_value<'s>(
    context: v8::Local<'s, v8::Context>,
    module: v8::Local<'s, v8::Module>,
) -> Option<v8::Local<'s, v8::Value>> {
    // SAFETY: as in `resolve_module`.
    v8::callback_scope!(unsafe scope, context);
    crate::frames::at_home(scope, |scope| crate::modules::on_evaluate(scope, module))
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
    crate::frames::at_home(scope, |scope| {
        crate::modules::on_import_meta(scope, module, meta);
    });
}

/// V8 asks whether a page may compile WebAssembly.
pub(crate) unsafe extern "C" fn allow_wasm(
    context: v8::Local<v8::Context>,
    _source: v8::Local<v8::String>,
) -> bool {
    // SAFETY: V8 passes the current context, valid for the whole callback.
    v8::callback_scope!(unsafe scope, context);
    crate::frames::at_home(scope, |scope| {
        if shared(scope).place.is_dead() {
            // The document is gone, and nobody can be asked: as if it was
            // refused, if there was a policy.
            return context.is_code_generation_from_strings_allowed();
        }
        crate::policy::allows(shared(scope), crate::ContentKind::Wasm, "")
    })
}

/// Reads what [`ScriptMeta::to_options`] stored with a script. Scripts that
/// were compiled without it (timers, handlers, `eval`) have an empty list.
///
/// [`ScriptMeta::to_options`]: crate::policy::ScriptMeta::to_options
pub(crate) fn script_meta(
    scope: &mut v8::PinScope,
    options: v8::Local<v8::Data>,
) -> crate::policy::ScriptMeta {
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

/// Counts and limits the memory of array buffers and WebAssembly, which V8's
/// heap limit does not cover. The isolate has it in a slot, for `stores`.
pub(crate) struct BufferBudget {
    used: AtomicUsize,
    limit: usize,
    refused: Arc<AtomicBool>,
}

impl BufferBudget {
    /// Each refusal sets `refused`.
    pub fn new(limit: usize, refused: Arc<AtomicBool>) -> Arc<BufferBudget> {
        Arc::new(BufferBudget { used: AtomicUsize::new(0), limit, refused })
    }

    /// Counts bytes that do not come from here, if there may be that many.
    pub fn take(&self, len: usize) -> bool {
        let before = self.used.fetch_add(len, Ordering::Relaxed);
        let fits = before.saturating_add(len) <= self.limit;
        if !fits {
            self.give_back(len);
            self.refused.store(true, Ordering::Relaxed);
        }
        fits
    }

    /// They are gone.
    pub fn give_back(&self, len: usize) {
        self.used.fetch_sub(len, Ordering::Relaxed);
    }

    fn allocate(&self, len: usize) -> *mut c_void {
        let before = self.used.fetch_add(len, Ordering::Relaxed);
        // V8 keeps the bytes of small typed arrays in its heap until something
        // asks for their buffer, and ends the process if there is none then.
        // Each has a larger object in the heap, which has a limit of its own.
        const IN_HEAP: usize = 64;
        if before.saturating_add(len) <= self.limit || len <= IN_HEAP {
            // Zeroed in all cases: fresh pages come zeroed from the system,
            // so large buffers cost nothing until touched.
            let data = if len >= OWN_PAGES {
                map(std::ptr::null_mut(), len)
            } else {
                // SAFETY: `calloc` has no preconditions.
                unsafe { calloc(len.max(1), 1) }
            };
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
    fn mmap(at: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, offset: i64)
        -> *mut c_void;
    fn munmap(at: *mut c_void, len: usize) -> i32;
}

/// Array buffers from this size on get pages of their own, which go back to
/// the system when the buffer goes. `malloc` keeps those of up to some
/// megabytes for good.
const OWN_PAGES: usize = 128 << 10;

/// Fresh private pages of zeros: readable and writable ones anywhere, or
/// inaccessible ones in place of those at `at`. Null if there are none.
fn map(at: *mut c_void, len: usize) -> *mut c_void {
    const READ_WRITE: i32 = 3;
    const PRIVATE: i32 = 2;
    const FIXED: i32 = 0x10;
    /// `MAP_ANON`, and `MAP_NORESERVE` for what is only address space.
    const EXTRA: (i32, i32) = if cfg!(target_os = "linux") {
        (0x20, 0x4000)
    } else {
        (0x1000, 0x40)
    };
    let (prot, flags) = if at.is_null() {
        (READ_WRITE, 0)
    } else {
        (0, FIXED | EXTRA.1)
    };
    // SAFETY: a mapping at an address of the system's choice touches nothing
    // that exists; one in place of others is only asked for by `give_back`.
    let pages = unsafe { mmap(at, len, prot, PRIVATE | EXTRA.0 | flags, -1, 0) };
    if pages as isize == -1 {
        return std::ptr::null_mut();
    }
    pages
}

/// Replaces pages of V8's heap by untouched ones, called when V8 makes them
/// inaccessible, that is when it has no more use for what is in them. V8
/// itself only advises the system that they are free, and macOS does not take
/// that advice for pages that are in its compressor already: they would count
/// for the process until it ends.
///
/// Only [`crate::platform`] calls this, from V8's page allocator.
pub(crate) fn give_back(at: *mut c_void, len: usize) {
    if cfg!(unix) && !at.is_null() {
        map(at, len);
    }
}

unsafe extern "C" fn buffer_allocate(budget: &BufferBudget, len: usize) -> *mut c_void {
    budget.allocate(len)
}

unsafe extern "C" fn buffer_free(budget: &BufferBudget, data: *mut c_void, len: usize) {
    budget.used.fetch_sub(len, Ordering::Relaxed);
    // SAFETY: V8 returns what `allocate` handed out, once, with its length,
    // which says where it came from.
    unsafe {
        if len >= OWN_PAGES {
            munmap(data, len);
        } else {
            free(data);
        }
    };
}

unsafe extern "C" fn budget_drop(budget: *const BufferBudget) {
    // SAFETY: `budget` came from `Arc::into_raw` below; V8 calls this once.
    drop(unsafe { Arc::from_raw(budget) });
}

/// An allocator for array buffers that fails beyond the budget, which script
/// sees as a `RangeError`.
pub(crate) fn limited_allocator(budget: Arc<BufferBudget>) -> v8::UniqueRef<v8::Allocator> {
    static VTABLE: v8::RustAllocatorVtable<BufferBudget> = v8::RustAllocatorVtable {
        allocate: buffer_allocate,
        allocate_uninitialized: buffer_allocate,
        free: buffer_free,
        drop: budget_drop,
        max_allocation_size: None,
    };
    let budget = Arc::into_raw(budget);
    // SAFETY: the functions match the handle type, `BufferBudget` is `Sync`,
    // and `budget_drop` frees it.
    unsafe { v8::new_rust_allocator(budget, &VTABLE) }
}

/// The memory of an array buffer on its way to another isolate.
pub(crate) struct MovedStore(Store);

enum Store {
    Shared(v8::SharedRef<v8::BackingStore>),
    /// From another process. It becomes a store where it arrives, as a process that only
    /// passes it on may have no V8.
    Plain(Vec<u8>),
}

// SAFETY: it is only made by `take`, which cuts the array buffer off, so that
// nothing on the old thread can reach the bytes and this is the only way to
// them. The count of references is atomic, and the allocator that frees the
// memory, `BufferBudget`, may be used on any thread and is kept alive by the
// store. Plain bytes may go anywhere.
unsafe impl Send for MovedStore {}

impl MovedStore {
    /// Detaches an array buffer. One that cannot be detached stays as it is,
    /// and what moves is empty.
    pub fn take(buffer: v8::Local<v8::ArrayBuffer>) -> MovedStore {
        let store = buffer.get_backing_store();
        // It only fails with a key, and ours have none.
        if buffer.detach(None) == Some(true) && buffer.was_detached() {
            return MovedStore(Store::Shared(store));
        }
        let nothing = v8::ArrayBuffer::new_backing_store_from_vec(Vec::new());
        MovedStore(Store::Shared(nothing.make_shared()))
    }

    /// One with these bytes.
    pub fn of(bytes: Vec<u8>) -> MovedStore {
        MovedStore(Store::Plain(bytes))
    }

    pub fn into_bytes(self) -> Vec<u8> {
        match self.0 {
            Store::Shared(store) => store.iter().map(std::cell::Cell::get).collect(),
            Store::Plain(bytes) => bytes,
        }
    }

    pub fn into_inner(self) -> v8::SharedRef<v8::BackingStore> {
        match self.0 {
            Store::Shared(store) => store,
            Store::Plain(bytes) => v8::ArrayBuffer::new_backing_store_from_vec(bytes).make_shared(),
        }
    }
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

// ----- the quick path -----

/// Where V8 keeps what [`Quick`] reads. All of it is what the inline functions
/// of V8's public headers compile to (`v8-internal.h`,
/// `v8-function-callback.h`), which Rust cannot inline. The V8 version is
/// pinned; the test `layout_is_v8s` compares each value with what the API says.
mod layout {
    /// `kApiTaggedSize`
    const TAGGED: usize = if cfg!(feature = "pointer-compression") {
        4
    } else {
        8
    };
    /// `kIsolateEmbedderDataOffset`, after the slot the `v8` crate keeps for
    /// itself.
    pub const ISOLATE_DATA: usize = 688 + 8;
    /// `kJSAPIObjectWithEmbedderSlotsHeaderSize`
    const FIELDS: usize = 3 * TAGGED
        + if cfg!(feature = "pointer-compression") {
            4
        } else {
            TAGGED
        };
    /// `kEmbedderDataSlotSize`
    const FIELD: usize = 2 * TAGGED;
    /// Indices into `FunctionCallbackInfo::values_`.
    pub const ARGC: usize = 0;
    pub const ISOLATE: usize = 5;
    pub const RESULT: usize = 6;
    pub const RECEIVER: usize = 9;
    pub const FIRST_ARG: usize = 10;

    /// A small integer as a tagged value.
    #[inline(always)]
    pub fn smi(value: i32) -> usize {
        if cfg!(feature = "pointer-compression") {
            ((value as isize) << 1) as usize
        } else {
            ((value as isize) << 32) as usize
        }
    }

    /// The value if it is a small integer.
    #[inline(always)]
    pub fn to_int(word: usize) -> Option<i32> {
        let value = if cfg!(feature = "pointer-compression") {
            word as u32 as i32 >> 1
        } else {
            (word as isize >> 32) as i32
        };
        (word & 1 == 0).then_some(value)
    }

    /// Whether a value is an object made from a template: its map has one of
    /// the types from `kFirstJSApiObjectType` to `kLastJSApiObjectType`.
    ///
    /// # Safety
    /// `word` is a live tagged value.
    #[inline(always)]
    pub unsafe fn is_api_object(word: usize) -> bool {
        // SAFETY: as above.
        (0x422..=0x80A).contains(&unsafe { kind(word) })
    }

    /// The same, or one of the next kind: anything made from a template of
    /// this crate, all of which have a field.
    ///
    /// # Safety
    /// `word` is a live tagged value.
    #[inline(always)]
    pub unsafe fn has_fields(word: usize) -> bool {
        // SAFETY: as above.
        unsafe { is_api_object(word) || is_special_object(word) }
    }

    /// The same for one with a handler for properties: a collection or a form.
    ///
    /// # Safety
    /// `word` is a live tagged value.
    #[inline(always)]
    pub unsafe fn is_special_object(word: usize) -> bool {
        // SAFETY: as above. `kJSSpecialApiObjectType`
        unsafe { kind(word) == 0x410 }
    }

    /// The instance type of an object, 0 if the value is none.
    ///
    /// # Safety
    /// `word` is a live tagged value.
    #[inline(always)]
    unsafe fn kind(word: usize) -> u16 {
        // Not a small integer, nor a weak reference.
        if word & 3 != 1 {
            return 0;
        }
        // SAFETY: every heap object starts with its map, which holds its type
        // at `kMapInstanceTypeOffset`.
        unsafe {
            let map = if cfg!(feature = "pointer-compression") {
                (word & !0xFFFF_FFFF) | *((word - 1) as *const u32) as usize
            } else {
                *((word - 1) as *const usize)
            };
            *((map - 1 + TAGGED + 4) as *const u16)
        }
    }

    /// Internal field `index` of an object, if it is a small integer of at
    /// least 0, else 0.
    ///
    /// # Safety
    /// `object` is the tagged address of a live object with that field.
    #[inline(always)]
    pub unsafe fn field(object: usize, index: i32) -> u32 {
        let at = object - 1 + FIELDS + index as usize * FIELD;
        // SAFETY: inside the object, per the contract. The fields are aligned
        // to `TAGGED` and only this thread changes them.
        unsafe {
            if cfg!(feature = "pointer-compression") {
                let raw = *(at as *const u32);
                if raw & 1 == 0 {
                    raw >> 1
                } else {
                    0
                }
            } else {
                let raw = *(at as *const usize);
                if raw & 1 == 0 {
                    (raw >> 32) as u32
                } else {
                    0
                }
            }
        }
    }
}

/// A tagged JavaScript value, read out of its handle. The garbage collector
/// does not know of it, so it is only good while nothing can allocate on the
/// V8 heap: in a [`Quick`] callback, whose lifetime it has.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Word<'q>(usize, PhantomData<&'q ()>);

impl Word<'_> {
    /// A number for hash tables. Changes when the object moves.
    #[inline(always)]
    pub fn address(self) -> usize {
        self.0
    }

    #[inline(always)]
    pub fn small_integer(self) -> Option<i32> {
        layout::to_int(self.0)
    }
}

/// The address of a string object, for hash tables. See [`Word::address`].
#[inline(always)]
pub(crate) fn address(string: v8::Local<v8::String>) -> usize {
    let slot: *const v8::String = &*string;
    // SAFETY: a `Local` points to a slot with a tagged value.
    unsafe { *slot.cast::<usize>() }
}

/// The values every isolate has at a fixed place in read-only space.
#[derive(Clone, Copy, Default)]
pub(crate) struct Roots {
    null: usize,
    yes: usize,
    no: usize,
    empty: usize,
}

impl Roots {
    pub fn new(scope: &v8::PinScope<'_, '_, ()>) -> Roots {
        let word = |value: v8::Local<v8::Value>| {
            let slot: *const v8::Value = &*value;
            // SAFETY: a `Local` points to a slot with a tagged value.
            unsafe { *slot.cast::<usize>() }
        };
        Roots {
            null: word(v8::null(scope).into()),
            yes: word(v8::Boolean::new(scope, true).into()),
            no: word(v8::Boolean::new(scope, false).into()),
            empty: word(v8::String::empty(scope).into()),
        }
    }
}

/// The arguments of a call from JavaScript for a function that finds its
/// result without the V8 API: no scope is opened and no handle is made, which
/// is most of what a call into this crate costs. There is no way to reach the
/// isolate from here, so nothing can allocate or run script.
#[derive(Clone, Copy)]
pub(crate) struct Quick<'q> {
    values: *const usize,
    shared: &'q Shared,
}

impl<'q> Quick<'q> {
    #[inline(always)]
    pub fn shared(&self) -> &'q Shared {
        self.shared
    }

    /// Reads an entry of the call's frame.
    #[inline(always)]
    fn value(&self, index: usize) -> usize {
        // SAFETY: `index` is one of the constants in `layout` or an argument
        // below the count; V8 keeps the frame until the callback returns.
        unsafe { *self.values.add(index) }
    }

    /// A field of the receiver, which the signature has checked.
    #[inline(always)]
    pub fn field(&self, index: i32) -> u32 {
        // SAFETY: only functions with a signature read fields of the receiver
        // (`Interface::quick`), so it is made from one of our templates.
        unsafe { layout::field(self.value(layout::RECEIVER), index) }
    }

    /// Whether the receiver is a node of the current document. The first
    /// argument has to be checked by those who use it.
    #[inline(never)]
    fn is_known(&self) -> bool {
        let word = Word(self.value(layout::RECEIVER), PhantomData);
        // SAFETY: the receiver is a live value, and an object from a template
        // has at least one field.
        let node = unsafe {
            if !layout::has_fields(word.0) {
                return false;
            }
            NodeId::from_index(layout::field(word.0, 0) as usize)
        };
        let state = self.shared.state.try_borrow();
        node.zip(state.ok())
            .is_some_and(|(n, s)| s.wrappers.get(n).is_some_and(|w| w.word(self) == word))
    }

    /// The receiver's node, see `bindings::this`.
    #[inline(always)]
    pub fn node(&self) -> Option<NodeId> {
        NodeId::from_index(self.field(0) as usize)
    }

    #[inline(always)]
    pub fn arg(&self, index: usize) -> Option<Word<'q>> {
        // The count is an `int` in a word of its own.
        (index < self.value(layout::ARGC) as u32 as usize)
            .then(|| Word(self.value(layout::FIRST_ARG + index), PhantomData))
    }

    /// The node an argument wraps, see `bindings::node_arg`.
    #[inline(always)]
    pub fn node_arg(&self, state: &State, index: usize) -> Option<NodeId> {
        let word = self.arg(index)?;
        // SAFETY: arguments are live values, and an object from a template has
        // at least one field.
        let node = unsafe {
            if !layout::has_fields(word.0) {
                return None;
            }
            NodeId::from_index(layout::field(word.0, 0) as usize)?
        };
        (state.wrappers.get(node)?.word(self) == word).then_some(node)
    }

    #[inline(always)]
    fn put(&self, word: usize) {
        // SAFETY: the frame has a slot for the result, which is ours to write;
        // `word` is a small integer, a root or the value of a live handle.
        // Compressed pointers leave the upper half as it is, like V8 does.
        unsafe {
            let slot = self.values.add(layout::RESULT).cast_mut();
            if cfg!(feature = "pointer-compression") {
                *slot.cast::<u32>() = word as u32;
            } else {
                *slot = word;
            }
        }
    }

    #[inline(always)]
    pub fn set<T>(&self, slot: &Slot<T>) {
        self.put(slot.word(self).0);
    }

    #[inline(always)]
    pub fn set_int(&self, value: i32) {
        debug_assert!((0..1 << 30).contains(&value));
        self.put(layout::smi(value));
    }

    #[inline(always)]
    pub fn set_bool(&self, value: bool) {
        let roots = &self.shared.roots;
        self.put(if value {
            roots.get().yes
        } else {
            roots.get().no
        });
    }

    #[inline(always)]
    pub fn set_null(&self) {
        self.put(self.shared.roots.get().null);
    }

    #[inline(always)]
    pub fn set_empty_string(&self) {
        self.put(self.shared.roots.get().empty);
    }
}

/// A V8 callback that asks `quick` first, and calls `slow` if that returns
/// `None`, which it must do before it has changed anything.
pub(crate) fn quick<Q, F>(_: Q, _: F) -> v8::FunctionCallback
where
    Q: Fn(Quick) -> Option<()> + Copy,
    F: v8::MapFnTo<v8::FunctionCallback> + Copy,
{
    /// The value of a function item or a closure without captures.
    #[inline(always)]
    fn only<T: Copy>() -> T {
        const { assert!(size_of::<T>() == 0) };
        // SAFETY: the type has no bytes, and `quick` was given a value of it.
        unsafe { std::ptr::NonNull::<T>::dangling().read() }
    }
    unsafe extern "C" fn call<Q, F>(info: *const v8::FunctionCallbackInfo)
    where
        Q: Fn(Quick) -> Option<()> + Copy,
        F: v8::MapFnTo<v8::FunctionCallback> + Copy,
    {
        let values = info.cast::<usize>();
        // SAFETY: V8 passes its frame, laid out as `layout` says; it holds the
        // isolate, whose data slot was filled by `set_shared`.
        let shared = unsafe {
            let isolate = *values.add(layout::ISOLATE);
            &**((isolate + layout::ISOLATE_DATA) as *const *const Shared)
        };
        let q = Quick { values, shared };
        // With several documents, the node may be that of another one.
        let known = !shared.multi.get() || q.is_known();
        if !known || only::<Q>()(q).is_none() {
            // Kept out of this function, whose own frame would be larger.
            let full = std::hint::black_box(only::<F>().map_fn_to());
            // SAFETY: the same call, passed on.
            unsafe { full(info) }
        }
    }
    call::<Q, F>
}

/// A handle that keeps an object alive, in half the space of a `v8::Global`:
/// that one also knows its isolate, here the caller does. Dropping it without
/// [`Slot::release`] keeps the object until the isolate goes.
pub(crate) struct Slot<T>(NonNull<T>);

impl<T> Slot<T> {
    pub fn new(isolate: &v8::Isolate, object: v8::Local<T>) -> Slot<T> {
        Slot(v8::Global::new(isolate, object).into_raw())
    }

    #[inline(always)]
    pub fn local<'s>(&self, scope: &v8::PinScope<'s, '_, ()>) -> v8::Local<'s, T> {
        v8::Local::new(scope, self.borrowed(scope))
    }

    /// The handle itself as a `Local`, which costs nothing.
    #[inline(always)]
    pub fn borrowed(&self, _: &v8::Isolate) -> v8::Local<'_, T> {
        // SAFETY: both are a pointer to a slot with a tagged value, and this
        // one lives at least as long as the borrow of `self`.
        unsafe { std::mem::transmute::<NonNull<T>, v8::Local<'_, T>>(self.0) }
    }

    #[inline(always)]
    pub fn word<'q>(&self, _: &Quick<'q>) -> Word<'q> {
        // SAFETY: the isolate is alive, as it is making a call, and so is the
        // slot until `release`.
        Word(unsafe { *self.0.as_ptr().cast::<usize>() }, PhantomData)
    }

    /// Whether both are handles of the same object. Strings with the same
    /// contents can be different objects.
    #[inline(always)]
    pub fn is(&self, other: v8::Local<T>) -> bool {
        let other: *const T = &*other;
        // SAFETY: as in `word`; the caller has a `Local`, so the isolate is
        // alive.
        unsafe { *self.0.as_ptr().cast::<usize>() == *other.cast::<usize>() }
    }

    pub fn into_global(self, isolate: &mut v8::Isolate) -> v8::Global<T> {
        // SAFETY: comes from `into_raw` in `new`, and `self` is gone. A
        // runtime's slots are only used with its own isolate.
        unsafe { v8::Global::from_raw(isolate, self.0) }
    }

    pub fn release(self, isolate: &mut v8::Isolate) {
        drop(self.into_global(isolate));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the quick path reads by itself is what V8's API returns.
    #[test]
    fn layout_is_v8s() {
        fn check(q: Quick) -> Option<()> {
            // Leaves the answer to `slow` unless all of it is as expected.
            assert_eq!(q.shared().time_origin.get(), 4321.0);
            let text = q.arg(0)?;
            let same = q.arg(1)? == text && q.arg(3).is_none();
            (same
                && q.arg(2)?.small_integer() == Some(-7)
                && q.field(0) == 5
                && q.field(1) == 0x3FFF_FFFF)
                .then(|| q.set_int(1234))
        }
        fn slow(
            scope: &mut v8::PinScope,
            args: v8::FunctionCallbackArguments,
            mut rv: v8::ReturnValue<v8::Value>,
        ) {
            assert_eq!(shared(scope).time_origin.get(), 4321.0);
            rv.set(args.this().into());
        }
        let config = crate::JsConfig::default();
        crate::platform::ensure_initialized(config.mode, None).unwrap();
        let (mut isolate, _) = crate::snapshot::new_isolate(config.mode, Default::default());
        let document = lean_dom::Document::new();
        let state = crate::runtime::new_shared(
            &config,
            Box::new(crate::ConsoleHost),
            document,
            "about:blank",
            Rc::default(),
            None,
            Default::default(),
        );
        state.time_origin.set(4321.0);
        set_shared(&mut isolate, &state);
        {
            v8::scope!(let scope, &mut isolate);
            let context = v8::Context::new(scope, Default::default());
            let scope = &mut v8::ContextScope::new(scope, context);
            let template = v8::FunctionTemplate::new_raw(scope, quick(check, slow));
            let objects = v8::ObjectTemplate::new(scope);
            objects.set_internal_field_count(2);
            let object = objects.new_instance(scope).unwrap();
            set_field(scope, object, 0, 5);
            set_field(scope, object, 1, 0x3FFF_FFFF);
            assert_eq!((field(object, 0), field(object, 1)), (5, 0x3FFF_FFFF));
            assert!(is_wrapper(object));
            let plain: v8::Local<v8::Object> = v8::Object::new(scope);
            assert!(!is_wrapper(plain) && !is_wrapper(context.global(scope)));
            let array: v8::Local<v8::Object> = v8::Array::new(scope, 3).into();
            assert!(!is_wrapper(array));
            let function = template.get_function(scope).unwrap();
            let function_object: v8::Local<v8::Object> = function.into();
            assert!(!is_wrapper(function_object));

            let text: v8::Local<v8::Value> = v8::String::new(scope, "text").unwrap().into();
            let number = v8::Integer::new(scope, -7).into();
            let result = function
                .call(scope, object.into(), &[text, text, number])
                .unwrap();
            assert_eq!(result.int32_value(scope), Some(1234));
            let result = function
                .call(scope, object.into(), &[text, number, number])
                .unwrap();
            assert!(result == object, "the full callback ran");

            // Roots, and a handle's own word.
            let roots = Roots::new(scope);
            assert_ne!(roots.null, 0);
            let slot = Slot::new(scope, object);
            assert!(slot.is(object) && !slot.is(plain) && slot.local(scope) == object);
            slot.release(scope);
        }
        drop(isolate);
    }
}
