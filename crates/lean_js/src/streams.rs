//! Answers to `fetch()` that arrive bit by bit.
//!
//! What has arrived stays here, as bytes, until script reads it: the host sees
//! how much that is and can stop reading.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crate::bindings::{guarded, Args, Ret, Scope};
use crate::event_loop::Call;
use crate::ffi;
use crate::sockets::Ticket;
use crate::state::Shared;
use crate::strings::{js_name, js_str};
use crate::workers::{self, Order};

/// The next part of a body.
#[derive(Debug)]
pub(crate) enum Piece {
    Data(Vec<u8>),
    End(Result<(), String>),
}

/// A body that has begun to arrive and that script has not read to its end.
#[derive(Default)]
pub(crate) struct Stream {
    pieces: VecDeque<(Piece, Option<Ticket>)>,
    pub waiting: Arc<AtomicUsize>,
    /// Script has asked for more than there was.
    wanted: bool,
    /// The last piece is there.
    pub over: bool,
}

/// Takes a piece from the host. Returns how many bytes wait for script.
pub(crate) fn on_piece(shared: &Shared, id: u32, piece: Piece) -> usize {
    let to_worker = workers::stream_of(shared, id);
    let waiting = match &to_worker {
        Some((_, _, waiting)) => Some(waiting.clone()),
        None => {
            let queues = shared.queues.borrow();
            let stream = queues.streams.get(&id).filter(|stream| !stream.over);
            stream.map(|stream| stream.waiting.clone())
        }
    };
    let Some(waiting) = waiting else { return 0 };
    let ticket = match &piece {
        Piece::Data(bytes) if bytes.is_empty() => return waiting.load(Ordering::Relaxed),
        Piece::Data(bytes) => Some(Ticket::new(&waiting, bytes.len())),
        Piece::End(_) => None,
    };
    match to_worker {
        Some((worker, own, _)) => {
            if let Piece::End(_) = piece {
                workers::forget_fetch(shared, id);
            }
            let order = Order::Piece(own, piece, ticket);
            shared.workers.borrow().send(worker, order);
        }
        None => accept(shared, id, piece, ticket),
    }
    waiting.load(Ordering::Relaxed)
}

/// Keeps a piece for the script of this runtime.
pub(crate) fn accept(shared: &Shared, id: u32, piece: Piece, ticket: Option<Ticket>) {
    let wake = {
        let queues = &mut *shared.queues.borrow_mut();
        let Some(stream) = queues.streams.get_mut(&id).filter(|stream| !stream.over) else {
            return;
        };
        stream.over = matches!(piece, Piece::End(_));
        stream.pieces.push_back((piece, ticket));
        std::mem::take(&mut stream.wanted)
    };
    if !wake {
        return;
    }
    let hook = shared.state.borrow().hooks.arrived.clone();
    if let Some(function) = hook {
        let args = Vec::new();
        let queues = &mut *shared.queues.borrow_mut();
        queues.tasks.push_back(Call { function, args, from: None });
        queues.arrived.push_back(id);
    }
}

/// Adds the functions of this module to the object only the prelude sees.
pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: v8::Local<v8::ObjectTemplate>) {
    macro_rules! add {
        ($($name:literal: $f:expr,)*) => {$({
            let f = guarded($f);
            crate::snapshot::record_function(f);
            let f = v8::FunctionTemplate::new(s, f);
            natives.set(js_name(s, $name).into(), f.into());
        })*};
    }
    add! {
        "nextPiece": next_piece,
        "arrived": arrived,
        "abortFetch": abort,
    }
}

/// `nextPiece(id)`: bytes, `null` at the end, a string that says why there is
/// no more, or `undefined` if there is nothing yet; then `Hooks::arrived` is
/// called once there is.
fn next_piece(scope: Scope, args: Args, mut rv: Ret) {
    let id = args.get(0).uint32_value(scope).unwrap_or(0);
    let piece = {
        let queues = &mut *ffi::shared(scope).queues.borrow_mut();
        let Some(stream) = queues.streams.get_mut(&id) else {
            return rv.set_null();
        };
        let Some((piece, _ticket)) = stream.pieces.pop_front() else {
            stream.wanted = true;
            return;
        };
        if let Piece::End(_) = piece {
            queues.streams.remove(&id);
        }
        piece
    };
    match piece {
        Piece::Data(bytes) => {
            if let Some(bytes) = crate::web::byte_array(scope, bytes) {
                rv.set(bytes.into());
            }
        }
        Piece::End(Ok(())) => rv.set_null(),
        Piece::End(Err(why)) => rv.set(js_str(scope, &why).into()),
    }
}

/// `arrived()`: the stream that the running task is about.
fn arrived(scope: Scope, _args: Args, mut rv: Ret) {
    if let Some(id) = ffi::shared(scope).queues.borrow_mut().arrived.pop_front() {
        rv.set_uint32(id);
    }
}

/// `abortFetch(id)`: script does not want the answer, or the rest of it.
fn abort(scope: Scope, args: Args, _rv: Ret) {
    let id = args.get(0).uint32_value(scope).unwrap_or(0);
    let shared = ffi::shared(scope);
    let known = {
        let queues = &mut *shared.queues.borrow_mut();
        let stream = queues.streams.remove(&id);
        queues.fetches.remove(&id).is_some() || stream.is_some_and(|stream| !stream.over)
    };
    if known {
        shared.host.borrow_mut().abort_fetch(id);
    }
}
