//! Process-wide V8 initialisation.

use std::sync::OnceLock;

use crate::error::{JsError, JsErrorKind};

/// How V8 executes code.
///
/// V8 reads this from process-wide flags that are frozen once it starts, so
/// the first [`JsRuntime`](crate::JsRuntime) of a process decides for all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JsMode {
    /// The full pipeline: interpreter, baseline and optimising compilers.
    #[default]
    Jit,
    /// Interpreter only: no executable memory, no WebAssembly, slower code.
    Jitless,
}

/// To be counted up when the runtime comes to use V8 in a way that its own
/// version does not tell, and code caches from before should not be used.
pub(crate) const FORMAT: u64 = 1;

/// The mode and the stack size in KB that V8 was started with.
static ACTIVE: OnceLock<(JsMode, Option<usize>)> = OnceLock::new();

/// Starts V8 on first use. Fails if it already runs with other settings; no
/// stack size means any will do.
pub(crate) fn ensure_initialized(mode: JsMode, stack_size: Option<usize>) -> Result<(), JsError> {
    let stack_kb = stack_size.map(|bytes| (bytes >> 10).max(64));
    let active = *ACTIVE.get_or_init(|| {
        if mode == JsMode::Jitless {
            v8::V8::set_flags_from_string("--jitless");
        }
        if let Some(kb) = stack_kb {
            // The per-isolate setting is overwritten while V8 15.8 creates
            // the isolate, which leaves the flag.
            v8::V8::set_flags_from_string(&format!("--stack-size={kb}"));
        }
        // With loop unrolling, V8 15.8 never sees a termination request in
        // some optimised loops, e.g. `for (;;) a.push(new Array(100))`. Such
        // a loop could neither be interrupted nor stopped at the heap limit.
        v8::V8::set_flags_from_string("--no-turboshaft-loop-unrolling");
        // Two workers are enough for concurrent marking and compilation; the
        // default is one per core.
        let platform = v8::new_default_platform(2, false).make_shared();
        v8::V8::initialize_platform(platform);
        v8::V8::initialize();
        (mode, stack_kb)
    });
    if active.0 == mode && (stack_kb.is_none() || stack_kb == active.1) {
        Ok(())
    } else {
        Err(JsError::new(
            JsErrorKind::Config,
            format!(
                "V8 already runs in this process with mode {:?} and stack size {:?} KB",
                active.0, active.1
            ),
        ))
    }
}

/// How much stack V8 uses at most.
pub(crate) fn stack_size() -> usize {
    ACTIVE.get().and_then(|a| a.1).unwrap_or(984) << 10
}

/// Runs the foreground work V8 has queued, such as finishing a concurrent GC.
pub(crate) fn pump(isolate: &v8::Isolate) {
    let platform = v8::V8::get_current_platform();
    while v8::Platform::pump_message_loop(&platform, isolate, false) {}
}
