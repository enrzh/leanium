//! WebGL: hands the calls of `prelude_webgl.js` to the host, which has the state and the graphics processor.
//!
//! A context belongs to a canvas of [`canvas`](crate::canvas), where the host puts its picture with
//! [`webgl_show`](crate::JsHost::webgl_show) by the end of the task that drew it. There everything else finds it:
//! layout, `drawImage`, `toDataURL`.

use crate::bindings::{add_native, Args, Natives, Ret, Scope};
use crate::canvas::CanvasId;
use crate::collect::collect;
use crate::ffi;
use crate::strings::{js_str, to_text};
use crate::web::byte_array;

/// What a call brings besides numbers.
#[derive(Clone, Debug, PartialEq)]
pub enum GlData {
    /// Nothing, or `null`.
    None,
    /// The bytes of an array.
    Bytes(Vec<u8>),
    /// Text.
    Text(String),
}

/// What a call returns.
#[derive(Clone, Debug, PartialEq)]
pub enum GlAnswer {
    /// `null`.
    None,
    /// A boolean.
    Bool(bool),
    /// A number.
    Number(f64),
    /// A list of numbers.
    Numbers(Vec<f64>),
    /// Text.
    Text(String),
    /// Bytes, such as pixels.
    Bytes(Vec<u8>),
    /// The name, size and type of an attribute or a uniform.
    Info(String, u32, u32),
}

/// What a page wants of a context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlAttributes {
    /// The canvas can be transparent.
    pub alpha: bool,
    /// There is a depth buffer.
    pub depth: bool,
    /// There is a stencil buffer.
    pub stencil: bool,
    /// The colors are multiplied by alpha.
    pub premultiplied: bool,
    /// What was drawn stays after it was shown.
    pub preserve: bool,
    /// Edges are smooth.
    pub smooth: bool,
    /// It is one of WebGL 2.
    pub is_two: bool,
    /// Refuse creation if only a slow fallback is available.
    pub fail_if_major_performance_caveat: bool,
}

/// Numbers of one call; `copyTexSubImage2D` and `uniform4f` have the most.
const MOST_NUMBERS: usize = 16;

/// Adds the functions of this module to those of canvases.
pub(crate) fn natives_into(s: &v8::PinScope<'_, '_, ()>, natives: Natives) {
    use add_native as add;
    add(s, natives, "gl", call);
    add(s, natives, "glOpen", open);
    add(s, natives, "glPending", pending);
    add(s, natives, "glShow", show);
    add(s, natives, "glTask", task);
}

fn task(scope: Scope, _args: Args, mut rv: Ret) {
    rv.set_double(ffi::shared(scope).state.borrow().canvases.gl_task as f64);
}

pub(crate) fn draws_webgl(scope: Scope, _args: Args, mut rv: Ret) {
    rv.set_bool(ffi::shared(scope).host.borrow_mut().draws_webgl());
}

/// `glPending()`: a context has something to show at the end of the task.
fn pending(scope: Scope, _args: Args, _rv: Ret) {
    ffi::shared(scope).state.borrow_mut().canvases.gl_pending = true;
}

/// `glOpen(id, width, height, alpha, depth, stencil, premultiplied, preserve, smooth, isTwo, failIfSlow)`: the size of its drawing buffer, or
/// `undefined` if there is no context to be had.
fn open(scope: Scope, args: Args, mut rv: Ret) {
    let id = CanvasId(args.get(0).uint32_value(scope).unwrap_or(0));
    let [width, height] = [1, 2].map(|i| args.get(i).uint32_value(scope).unwrap_or(0));
    let [alpha, depth, stencil, premultiplied, preserve, smooth, is_two] = [3, 4, 5, 6, 7, 8, 9].map(|i| args.get(i).is_true());
    let attributes = GlAttributes { alpha, depth, stencil, premultiplied, preserve, smooth, is_two, fail_if_major_performance_caveat: args.get(10).is_true() };
    let mut opened = ffi::shared(scope).host.borrow_mut().webgl_open(id, width, height, attributes);
    if opened.is_none() {
        // Those that script has dropped may be all that is in the way.
        collect(scope);
        opened = ffi::shared(scope).host.borrow_mut().webgl_open(id, width, height, attributes);
    }
    if let Some(size) = opened {
        rv.set(numbers(scope, &size.map(f64::from)).into());
    }
}

/// `glShow(id)`: puts what was drawn on the canvas. False on loss or a pending picture.
fn show(scope: Scope, args: Args, mut rv: Ret) {
    let id = CanvasId(args.get(0).uint32_value(scope).unwrap_or(0));
    let shared = ffi::shared(scope);
    shared.state.borrow_mut().canvases.mark(id.0);
    rv.set_bool(shared.host.borrow_mut().webgl_show(id));
}

/// `gl(id, call, data, ...numbers)`
fn call(scope: Scope, args: Args, mut rv: Ret) {
    rv.set_null();
    let id = CanvasId(args.get(0).uint32_value(scope).unwrap_or(0));
    let call = args.get(1).uint32_value(scope).unwrap_or(0);
    let mut list = [0.0; MOST_NUMBERS];
    let count = (args.length().max(3) as usize - 3).min(MOST_NUMBERS);
    for (i, n) in list.iter_mut().enumerate().take(count) {
        // Converting can run script of the page, and that can throw.
        let Some(v) = args.get(i as i32 + 3).number_value(scope) else { return };
        *n = v;
    }
    let value = args.get(2);
    let data = if let Ok(view) = v8::Local::<v8::ArrayBufferView>::try_from(value) {
        let mut bytes = vec![0; view.byte_length()];
        let copied = view.copy_contents(&mut bytes);
        bytes.truncate(copied);
        GlData::Bytes(bytes)
    } else if let Ok(buffer) = v8::Local::<v8::ArrayBuffer>::try_from(value) {
        let len = buffer.byte_length();
        let Some(view) = v8::Uint8Array::new(scope, buffer, 0, len) else { return };
        let mut bytes = vec![0; len];
        let copied = view.copy_contents(&mut bytes);
        bytes.truncate(copied);
        GlData::Bytes(bytes)
    } else if value.is_string() {
        match to_text(scope, value) {
            Some(text) => GlData::Text(text),
            None => return,
        }
    } else {
        GlData::None
    };
    let answer = ffi::shared(scope).host.borrow_mut().webgl(id, call, &list[..count], data);
    match answer {
        GlAnswer::None => {}
        GlAnswer::Bool(v) => rv.set_bool(v),
        GlAnswer::Number(v) => rv.set_double(v),
        GlAnswer::Numbers(v) => rv.set(numbers(scope, &v).into()),
        GlAnswer::Text(v) => rv.set(js_str(scope, &v).into()),
        GlAnswer::Bytes(v) => {
            if let Some(array) = byte_array(scope, v) {
                rv.set(array.into());
            }
        }
        GlAnswer::Info(name, size, kind) => {
            let values: [v8::Local<v8::Value>; 3] = [js_str(scope, &name).into(), v8::Number::new(scope, size.into()).into(), v8::Number::new(scope, kind.into()).into()];
            rv.set(v8::Array::new_with_elements(scope, &values).into());
        }
    }
}

fn numbers<'s>(scope: &v8::PinScope<'s, '_>, list: &[f64]) -> v8::Local<'s, v8::Array> {
    let values: Vec<v8::Local<v8::Value>> = list.iter().map(|v| v8::Number::new(scope, *v).into()).collect();
    v8::Array::new_with_elements(scope, &values)
}
