//! Bridge for optional desktop devices. Only the interactive embedder enables them.
use crate::bindings::{Args, Ret, Scope};
use crate::{
    ffi,
    strings::{js_str, to_text},
};
use lean_sys::desktop;

pub(crate) fn device(scope: Scope, args: Args, mut rv: Ret) {
    let shared = ffi::shared(scope);
    let allowed =
        desktop::enabled() && shared.place.is_main() && shared.place.sandbox.get().is_none();
    let op = args.get(0).uint32_value(scope).unwrap_or_default();
    if op == 0 {
        return rv.set_bool(allowed);
    }
    if !allowed {
        return;
    }
    match op {
        1 => {
            if !shared.host.borrow_mut().desktop_visible() {
                return;
            }
            let pads = desktop::pads();
            let mut state = shared.state.borrow_mut();
            // The first deliberate interaction with a controller reveals it.
            state.pad_active |= pads.iter().any(|pad| pad[4..].iter().any(|v| *v > 0.5));
            if !state.pad_active {
                return;
            }
            drop(state);
            let all: Vec<v8::Local<v8::Value>> = pads
                .iter()
                .flatten()
                .map(|&v| v8::Number::new(scope, v as f64).into())
                .collect();
            rv.set(v8::Array::new_with_elements(scope, &all).into());
        }
        2 => {
            let voices = desktop::voices();
            let list: Vec<v8::Local<v8::Value>> = voices
                .iter()
                .flatten()
                .map(|s| js_str(scope, s).into())
                .collect();
            rv.set(v8::Array::new_with_elements(scope, &list).into());
        }
        3 => {
            if !shared.state.borrow().live.activation(shared.now()).0 {
                return rv.set_bool(false);
            }
            let (Some(text), Some(id), Some(lang)) = (
                to_text(scope, args.get(1)),
                to_text(scope, args.get(2)),
                to_text(scope, args.get(3)),
            ) else {
                return;
            };
            let controls = [4, 5, 6].map(|i| args.get(i).number_value(scope).unwrap_or(1.) as f32);
            rv.set_bool(
                shared
                    .state
                    .borrow_mut()
                    .speech
                    .speak(&text, &id, &lang, controls),
            );
        }
        4..=7 => rv.set_bool(shared.state.borrow().speech.control(op - 4)),
        _ => {}
    }
}
