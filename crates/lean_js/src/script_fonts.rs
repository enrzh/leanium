//! `FontFace` and `document.fonts`: the host reads, fetches and shows the fonts, script has their
//! numbers.

use crate::bindings::{Args, Ret, Scope};
use crate::canvas::CanvasFont;
use crate::ffi;
use crate::host::{FontOrder, FontText};
use crate::strings::{js_str, to_text};

/// Longest text of a source or a descriptor; what is longer is no font.
const MAX_TEXT: usize = 64 << 10;
/// Largest file. The host has a limit of its own, which is lower.
const MAX_BYTES: usize = 32 << 20;

/// `scriptFont(number, order, family, source, descriptors)`: 0 loads it, 1 shows it and 2 takes
/// it away. Whether that was done, or `undefined` if the answer comes later.
pub(crate) fn script_font(scope: Scope, args: Args, mut rv: Ret) {
    rv.set_bool(false);
    let number = args.get(0).uint32_value(scope).unwrap_or(0);
    let order = match args.get(1).uint32_value(scope) {
        Some(0) => {
            let Some(family) = to_text(scope, args.get(2)) else { return };
            let source = args.get(3);
            let (source, data) = match v8::Local::<v8::ArrayBufferView>::try_from(source) {
                Ok(view) if view.byte_length() > MAX_BYTES => return,
                Ok(view) => {
                    let mut bytes = vec![0; view.byte_length()];
                    view.copy_contents(&mut bytes);
                    (String::new(), Some(bytes))
                }
                Err(_) => match to_text(scope, source) {
                    Some(text) => (text, None),
                    None => return,
                },
            };
            let mut descriptors: [String; 5] = Default::default();
            if let Ok(list) = v8::Local::<v8::Array>::try_from(args.get(4)) {
                for (i, out) in descriptors.iter_mut().enumerate() {
                    let Some(value) = list.get_index(scope, i as u32) else { return };
                    let Some(text) = to_text(scope, value) else { return };
                    *out = text;
                }
            }
            if family.len().max(source.len()) > MAX_TEXT || descriptors.iter().any(|d| d.len() > MAX_TEXT) {
                return;
            }
            let [style, weight, stretch, unicode_range, display] = descriptors;
            FontOrder::Load { text: FontText { family, source, style, weight, stretch, unicode_range, display }, data }
        }
        Some(1) => FontOrder::Show,
        _ => FontOrder::Hide,
    };
    let done = {
        let shared = ffi::shared(scope);
        let state = &mut *shared.state.borrow_mut();
        let mut host = shared.host.borrow_mut();
        host.script_font(&state.view(), number, order)
    };
    match done {
        Some(done) => rv.set_bool(done),
        None => rv.set_undefined(),
    }
}

/// `fontsFor(size, weight, italic, families, text, number)`: the faces for a text, six values
/// for each: its number or 0, whether it is here, family, style, weight and rule index. With a number they
/// are loaded, and it is `undefined` if that takes a while.
pub(crate) fn fonts_for(scope: Scope, args: Args, mut rv: Ret) {
    // With no font shorthand, list the rules. A single argument asks for a
    // specific face, even if its unicode-range contains no printable character.
    if args.length() <= 1 {
        let load = (args.length() == 1).then(|| args.get(0).uint32_value(scope)).flatten().map(|n| n as usize);
        let faces = {
            let shared = ffi::shared(scope);
            let state = &mut *shared.state.borrow_mut();
            let mut host = shared.host.borrow_mut();
            host.sheet_fonts(&state.view(), load)
        };
        let mut values: Vec<v8::Local<v8::Value>> = Vec::new();
        for f in faces {
            values.push(v8::Integer::new_from_unsigned(scope, f.rule as u32).into());
            for text in [f.key.as_str(), &f.family, f.style, &f.weight, &f.range, f.status] {
                values.push(js_str(scope, text).into());
            }
        }
        rv.set(v8::Array::new_with_elements(scope, &values).into());
        return;
    }
    let (Some(families), Some(text)) = (to_text(scope, args.get(3)), to_text(scope, args.get(4))) else { return };
    let font = CanvasFont {
        size: args.get(0).number_value(scope).unwrap_or(10.0) as f32,
        weight: args.get(1).number_value(scope).unwrap_or(400.0).clamp(1.0, 1000.0) as u16,
        italic: args.get(2).boolean_value(scope),
        families: families.into(),
        ..CanvasFont::default()
    };
    let number = args.get(5).uint32_value(scope).filter(|n| *n > 0);
    let found = {
        let shared = ffi::shared(scope);
        let state = &mut *shared.state.borrow_mut();
        let mut host = shared.host.borrow_mut();
        host.fonts_for(&state.view(), &font, &text, number)
    };
    let Some(found) = found else { return };
    let mut values: Vec<v8::Local<v8::Value>> = Vec::with_capacity(found.len() * 6);
    for f in &found {
        let (low, high) = f.weight;
        let weight = if low == high { low.to_string() } else { format!("{low} {high}") };
        values.push(v8::Integer::new_from_unsigned(scope, f.number).into());
        values.push(v8::Boolean::new(scope, f.here).into());
        values.push(js_str(scope, &f.family).into());
        values.push(js_str(scope, f.style).into());
        values.push(js_str(scope, &weight).into());
        values.push(v8::Integer::new_from_unsigned(scope, f.rule as u32).into());
    }
    rv.set(v8::Array::new_with_elements(scope, &values).into());
}
