//! `WebAssembly.compileStreaming` and `instantiateStreaming`: V8 compiles while
//! the answer arrives.
//!
//! V8 has the two functions, asks the policy, and makes the promises. What the
//! source is, whether it may be compiled and how its body is read is up to the
//! prelude (`internals.compileFrom`). The bytes go from there to V8 piece by
//! piece, and nobody ever has all of them but V8.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use crate::bindings::{Args, Natives, Ret, Scope};
use crate::events::Call;
use crate::ffi;
use crate::state::Shared;
use crate::strings::js_str;

/// The longest module. V8 would take 1 GB, and keeps the bytes for as long as
/// there is something of the module.
const MAX_BYTES: usize = 256 << 20;
/// A stream can stay open forever, even without any bytes.
const MAX_STREAMS: usize = 16;
const MAX_TOTAL: usize = 256 << 20;
/// Longer addresses, as those with `data:`, are not kept with the module.
const MAX_URL: usize = 2048;
/// So much is copied at once.
const PIECE: usize = 64 << 10;

struct Compile {
    /// The number of the document that waits for it.
    place: u32,
    bytes: usize,
    streaming: v8::WasmStreaming<false>,
}

/// The modules that are being read, of all documents of an isolate. They have
/// to be gone before the isolate is, see [`end_all`].
#[derive(Default)]
pub(crate) struct Compiles {
    list: RefCell<HashMap<u32, Compile>>,
    last: Cell<u32>,
    // Include streams temporarily outside the map while V8 has their bytes.
    active: Cell<usize>,
    total: Cell<usize>,
}

impl Compiles {
    // V8 may call back, so nothing is borrowed while it works.
    fn take(&self, id: u32) -> Option<Compile> {
        let compile = self.list.borrow_mut().remove(&id)?;
        self.release(&compile);
        Some(compile)
    }

    fn release(&self, compile: &Compile) {
        self.active.set(self.active.get().saturating_sub(1));
        self.total
            .set(self.total.get().saturating_sub(compile.bytes));
    }

    fn charge(&self, bytes: &mut usize, length: usize) -> bool {
        let total = self.total.get().saturating_add(length);
        let module = bytes.saturating_add(length);
        if total > MAX_TOTAL || module > MAX_BYTES {
            return false;
        }
        self.total.set(total);
        *bytes = module;
        true
    }
}

/// V8 has the source of a module: what the promise was fulfilled with that
/// script has given.
pub(crate) fn begin<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    source: v8::Local<'s, v8::Value>,
    streaming: v8::WasmStreaming<false>,
) {
    crate::frames::at_home(scope, |scope| {
        let shared = ffi::shared(scope);
        let hook = shared.state.borrow().hooks.host.clone();
        let Some(hook) = hook.filter(|_| !shared.place.is_dead()) else {
            return streaming.abort(None);
        };
        let compiles = &shared.heap.compiles;
        if compiles.active.get() >= MAX_STREAMS {
            let message = js_str(scope, "too many WebAssembly streams");
            return streaming.abort(Some(v8::Exception::type_error(scope, message)));
        }
        let mut id = compiles.last.get().wrapping_add(1);
        while compiles.list.borrow().contains_key(&id) {
            id = id.wrapping_add(1);
        }
        compiles.active.set(compiles.active.get() + 1);
        compiles.last.set(id);
        let place = shared.place.id;
        let compile = Compile { place, bytes: 0, streaming };
        compiles.list.borrow_mut().insert(id, compile);
        crate::html::complete(scope);
        v8::tc_scope!(let tc, scope);
        let call = v8::Integer::new(tc, Call::Compile as i32).into();
        let number = v8::Integer::new_from_unsigned(tc, id).into();
        let this = v8::undefined(tc).into();
        let hook = v8::Local::new(tc, &hook);
        if hook.call(tc, this, &[call, source, number]).is_none() {
            let error = if tc.has_terminated() { None } else { tc.exception() };
            tc.reset();
            if let Some(compile) = compiles.take(id) {
                compile.streaming.abort(error);
            }
        }
    });
}

/// Gives up what a document waits for, of which nothing will run any more. The
/// isolate has to be entered.
pub(crate) fn end(shared: &Shared) {
    let id = shared.place.id;
    end_some(shared, |place| place == id);
}

/// The same for all documents, before the isolate goes.
pub(crate) fn end_all(shared: &Shared) {
    end_some(shared, |_| true);
}

fn end_some(shared: &Shared, over: impl Fn(u32) -> bool) {
    let compiles = &shared.heap.compiles;
    let ids: Vec<u32> = {
        let list = compiles.list.borrow();
        let ended = list.iter().filter(|(_, c)| over(c.place));
        ended.map(|(&id, _)| id).collect()
    };
    for id in ids {
        if let Some(compile) = compiles.take(id) {
            compile.streaming.abort(None);
        }
    }
}

/// Adds the functions of this module to the object only the prelude sees.
pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    crate::bindings::add_native(s, natives, "compileNamed", named);
    crate::bindings::add_native(s, natives, "compilePiece", piece);
    crate::bindings::add_native(s, natives, "compileEnd", finish);
}

/// `compileNamed(id, url)`: where the module is from, for traces.
fn named(scope: Scope, args: Args, _rv: Ret) {
    let id = args.get(0).uint32_value(scope).unwrap_or(0);
    let url = args.get(1).to_rust_string_lossy(scope);
    // V8 takes a text that ends with a zero.
    if url.len() > MAX_URL || url.contains('\0') {
        return;
    }
    if let Some(compile) = ffi::shared(scope).heap.compiles.list.borrow_mut().get_mut(&id) {
        compile.streaming.set_url(&url);
    }
}

/// `compilePiece(id, bytes)`: the next bytes. Returns a text if they cannot be
/// taken.
fn piece(scope: Scope, args: Args, mut rv: Ret) {
    let id = args.get(0).uint32_value(scope).unwrap_or(0);
    let Ok(array) = v8::Local::<v8::Uint8Array>::try_from(args.get(1)) else {
        return rv.set(js_str(scope, "a piece of the body is not a Uint8Array").into());
    };
    let compiles = &ffi::shared(scope).heap.compiles;
    let Some(mut compile) = compiles.list.borrow_mut().remove(&id) else {
        return;
    };
    let length = array.byte_length();
    if !compiles.charge(&mut compile.bytes, length) {
        compiles.release(&compile);
        // Abort before cancellation can call back into script.
        let message = js_str(scope, "WebAssembly streaming byte limit exceeded");
        compile
            .streaming
            .abort(Some(v8::Exception::type_error(scope, message)));
        return rv.set(message.into());
    }
    // V8 copies what it gets. The array is of script, which may change it, so
    // it is read through a small copy.
    let mut buffer = vec![0; length.min(PIECE)];
    let mut at = 0;
    while at < length {
        let count = (length - at).min(PIECE);
        let Some(part) = array.buffer(scope).and_then(|all| {
            v8::Uint8Array::new(scope, all, array.byte_offset() + at, count)
        }) else {
            break;
        };
        let copied = part.copy_contents(&mut buffer[..count]);
        compile.streaming.on_bytes_received(&buffer[..copied]);
        at += count;
    }
    compiles.list.borrow_mut().insert(id, compile);
}

/// `compileEnd(id)`: that was all. `compileEnd(id, error)`: the promise is
/// rejected with it.
fn finish(scope: Scope, args: Args, _rv: Ret) {
    let id = args.get(0).uint32_value(scope).unwrap_or(0);
    let compile = ffi::shared(scope).heap.compiles.take(id);
    let Some(Compile { streaming, .. }) = compile else { return };
    if args.length() > 1 {
        streaming.abort(Some(args.get(1)));
    } else {
        streaming.finish();
    }
}

#[test]
fn streams_share_the_byte_limit() {
    let streams = Compiles::default();
    let (mut a, mut b) = (0, 0);
    assert!(streams.charge(&mut a, MAX_TOTAL - 1));
    assert!(streams.charge(&mut b, 1));
    assert!(!streams.charge(&mut b, 1));
    assert!(!streams.charge(&mut a, usize::MAX));
    assert_eq!((b, streams.total.get()), (1, MAX_TOTAL));
}
